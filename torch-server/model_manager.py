"""Model Manager - Slot-based model loading and unloading."""

import asyncio
import gc
import logging
import traceback
import uuid
from contextlib import asynccontextmanager
from dataclasses import dataclass, field
from enum import Enum
from functools import cached_property
from typing import Any, Optional

import torch

from device_manager import DeviceManager
from image_generation import DIFFUSERS_IMAGE
from text_generation import TextFacts, require_runnable, text_facts
from video_generation import DIFFUSERS_VIDEO

logger = logging.getLogger(__name__)

EXPECTED_LOAD_ERRORS = (OSError, RuntimeError, ValueError, KeyError)
EXPECTED_UNLOAD_ERRORS = (OSError, RuntimeError, AttributeError)
# Loader-detected types that are not causal text generators.
NON_TEXT_MODEL_TYPES = frozenset(
    {
        "speech-recognition",
        "speech-synthesis",
        "speech",
        DIFFUSERS_IMAGE,
        DIFFUSERS_VIDEO,
        "text-embedding",
        "text-rerank",
    }
)


class SlotConflict(RuntimeError):
    """The slot registry or a device lease refuses the request in its current state.

    ``code`` is a stable machine-readable reason; the message is caller-safe.
    """

    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code


class SlotState(str, Enum):
    UNLOADED = "unloaded"
    LOADING = "loading"
    READY = "ready"
    UNLOADING = "unloading"
    ERROR = "error"


@dataclass
class LoadedModel:
    model: Any
    tokenizer: Any
    device: torch.device
    model_type: Optional[str] = None

    @property
    def generates_text(self) -> bool:
        return self.model_type not in NON_TEXT_MODEL_TYPES and self.tokenizer is not None

    @cached_property
    def text(self) -> TextFacts:
        """What a text model declares about itself."""
        return text_facts(self.model, self.tokenizer)


class DeviceLock(asyncio.Lock):
    """A device's lease. Who waits for it gets it in turn."""

    def __init__(self):
        super().__init__()
        self._waiting = 0

    async def acquire(self) -> bool:
        self._waiting += 1
        try:
            return await super().acquire()
        finally:
            self._waiting -= 1

    @property
    def busy(self) -> bool:
        """Whether the lease is held or already promised to one who waits for
        it; between the two, ``locked`` says it is free."""
        return self.locked() or self._waiting > 0


@dataclass
class ModelSlot:
    slot_id: str
    model_name: str
    model_path: str
    device: str
    state: SlotState = SlotState.UNLOADED
    gpu_memory_bytes: Optional[int] = None
    ram_memory_bytes: Optional[int] = None
    model_type: Optional[str] = None
    _loaded: Optional[LoadedModel] = field(default=None, repr=False)

    def to_dict(self) -> dict:
        slot = {
            "slot_id": self.slot_id,
            "model_name": self.model_name,
            "model_path": self.model_path,
            "device": self.device,
            "state": self.state.value,
            "gpu_memory_bytes": self.gpu_memory_bytes,
            "ram_memory_bytes": self.ram_memory_bytes,
            "model_type": self.model_type,
        }
        # A loaded video slot reports the generation facts its package
        # declares, an image slot the inputs its pipelines take, and a text
        # slot its context and what its chat template reads.
        if self._loaded is not None and self._loaded.generates_text:
            slot["text_generation"] = self._loaded.text.to_dict()
        model = getattr(self._loaded, "model", None)
        facts = getattr(model, "facts", None)
        if self.model_type == DIFFUSERS_VIDEO and facts is not None:
            slot["generation"] = facts.to_dict()
        slot_facts = getattr(model, "slot_facts", None)
        if self.model_type == DIFFUSERS_IMAGE and slot_facts is not None:
            slot["image_generation"] = slot_facts()
        return slot


class ModelManager:
    """Manages model loading/unloading with slot-based multi-model support."""

    def __init__(
        self,
        device_manager: DeviceManager,
        max_loaded_models: int = 4,
    ):
        self.device_manager = device_manager
        self.max_loaded_models = max_loaded_models
        self.slots: dict[str, ModelSlot] = {}
        self._device_locks: dict[str, DeviceLock] = {}
        self._registry_lock = asyncio.Lock()

    def _get_device_lock(self, device_str: str) -> "DeviceLock":
        if device_str not in self._device_locks:
            self._device_locks[device_str] = DeviceLock()
        return self._device_locks[device_str]

    def list_slots(self) -> list[dict]:
        return [slot.to_dict() for slot in self.slots.values()]

    def get_slot(self, slot_id: str) -> Optional[ModelSlot]:
        return self.slots.get(slot_id)

    async def set_max_loaded_models(self, max_loaded_models: int) -> None:
        """Update slot limit without invalidating active or loading slots."""
        async with self._registry_lock:
            active_count = self._active_slot_count()
            if max_loaded_models < active_count:
                raise SlotConflict(
                    "slot_limit_conflict",
                    f"Cannot reduce max_loaded_models to {max_loaded_models}; "
                    f"{active_count} models are active or loading.",
                )
            self.max_loaded_models = max_loaded_models

    async def load(
        self,
        model_path: str,
        model_name: str,
        device_str: str = "auto",
        model_type: Optional[str] = None,
        pipeline_path: Optional[str] = None,
        declarations: Optional[dict] = None,
    ) -> ModelSlot:
        """Load and publish a slot while retaining device custody through cancellation.

        Cancellation waits for the loader and abandoned-result cleanup before
        publishing ERROR and propagating the caller's cancellation.
        """
        resolved_device = self.device_manager.resolve_device(device_str)
        device_label = str(resolved_device)

        async with self._registry_lock:
            active_count = self._active_slot_count()
            if active_count >= self.max_loaded_models:
                raise SlotConflict(
                    "slot_limit_reached",
                    f"Maximum loaded models ({self.max_loaded_models}) reached. "
                    "Unload a model first.",
                )

            slot_id = str(uuid.uuid4())[:8]
            while slot_id in self.slots:
                slot_id = str(uuid.uuid4())[:8]
            slot = ModelSlot(
                slot_id=slot_id,
                model_name=model_name,
                model_path=model_path,
                device=device_label,
                state=SlotState.LOADING,
                model_type=model_type,
            )
            self.slots[slot_id] = slot
            lock = self._get_device_lock(device_label)

        worker = None
        try:
            async with lock:
                loaded = None
                try:
                    if model_type == DIFFUSERS_VIDEO:
                        worker = asyncio.create_task(
                            asyncio.to_thread(self._load_video, model_path, resolved_device)
                        )
                    elif model_type == DIFFUSERS_IMAGE:
                        worker = asyncio.create_task(
                            asyncio.to_thread(
                                self._load_image, model_path, pipeline_path, resolved_device
                            )
                        )
                    else:
                        worker = asyncio.create_task(
                            self._load_model(model_path, resolved_device, model_type, declarations)
                        )
                    loaded = await asyncio.shield(worker)
                    # Every loader retains the device until READY is published,
                    # or an abandoned result is disposed and ERROR is published.
                    await self._publish_loaded(slot, loaded, model_type, resolved_device)
                except asyncio.CancelledError:
                    current = asyncio.current_task()
                    if current is not None:
                        current.uncancel()
                    await self._finish_abandoned_load(slot_id, worker, loaded)
                    raise
                except EXPECTED_LOAD_ERRORS:
                    cancellation = await self._finish_abandoned_load(slot_id, worker, loaded)
                    logger.exception("Failed to load model %s", model_name)
                    if cancellation is not None:
                        raise cancellation
                    raise
                except Exception:
                    cancellation = await self._finish_abandoned_load(slot_id, worker, loaded)
                    logger.exception("Unexpected failure while loading model %s", model_name)
                    if cancellation is not None:
                        raise cancellation
                    raise
        except asyncio.CancelledError:
            if worker is None:
                # The slot was reserved, but no device worker was started.
                current = asyncio.current_task()
                if current is not None:
                    current.uncancel()
                await self._finish_abandoned_load(slot_id, None, None)
            raise
        logger.info("Model loaded: %s on %s (slot %s)", model_name, device_label, slot_id)
        return slot

    async def _publish_loaded(
        self,
        slot: ModelSlot,
        loaded: LoadedModel,
        model_type: Optional[str],
        resolved_device: torch.device,
    ) -> None:
        async with self._registry_lock:
            if resolved_device.type == "cuda":
                gpu_memory_bytes = self.device_manager.get_device_memory_used(resolved_device)
                ram_memory_bytes = None
            else:
                gpu_memory_bytes = None
                ram_memory_bytes = _estimate_model_ram(loaded.model)
            slot._loaded = loaded
            slot.model_type = loaded.model_type or model_type
            slot.gpu_memory_bytes = gpu_memory_bytes
            slot.ram_memory_bytes = ram_memory_bytes
            slot.state = SlotState.READY

    async def _finish_abandoned_load(
        self,
        slot_id: str,
        worker: Optional[asyncio.Task],
        loaded: Optional[LoadedModel],
    ) -> Optional[asyncio.CancelledError]:
        """Own slot terminalization through repeated cancellation of the caller."""

        async def cleanup() -> None:
            abandoned = loaded
            if worker is not None:
                # Poll instead of awaiting the wrapper: cancelling that task
                # could release the device before its executor thread stops.
                while not worker.done():
                    await asyncio.sleep(0.01)
                if not worker.cancelled() and worker.exception() is None:
                    abandoned = worker.result()
            try:
                if abandoned is not None:
                    abandoned.model = None
                    abandoned.tokenizer = None
                    if getattr(abandoned.device, "type", None) == "cuda":
                        # No unload follows that would give the memory back.
                        torch.cuda.empty_cache()
            finally:
                await self._mark_slot_error(slot_id)

        cleanup_task = asyncio.create_task(cleanup())
        owner_cancellation = None
        while not cleanup_task.done():
            try:
                await asyncio.shield(cleanup_task)
            except asyncio.CancelledError as cancellation:
                if owner_cancellation is None:
                    owner_cancellation = cancellation
                current = asyncio.current_task()
                if current is not None:
                    current.uncancel()
        cleanup_task.result()
        return owner_cancellation

    @staticmethod
    def _load_image(model_path, pipeline_path, device) -> LoadedModel:
        from pathlib import Path

        from diffusion import finish_device_work
        from image_generation import load_image_pipeline

        failure = None
        try:
            adapter = load_image_pipeline(
                Path(model_path),
                device,
                Path(pipeline_path) if pipeline_path is not None else None,
            )
            return LoadedModel(adapter, None, device, DIFFUSERS_IMAGE)
        except BaseException as error:
            failure = error
            raise
        finally:
            # Loading kernels finish before the device lease is released; a
            # synchronize failure never masks the loader's own error.
            finish_device_work(device, failure)

    @staticmethod
    def _load_video(model_path, device) -> LoadedModel:
        from pathlib import Path

        from diffusion import finish_device_work
        from video_generation import load_video_pipeline

        failure = None
        try:
            adapter = load_video_pipeline(Path(model_path), device)
            return LoadedModel(adapter, None, device, DIFFUSERS_VIDEO)
        except BaseException as error:
            failure = error
            raise
        finally:
            finish_device_work(device, failure)

    @asynccontextmanager
    async def image_lease(self, model_name: str):
        """Reject queued work and retain the same device lease used by loading."""
        slot = next((s for s in self.slots.values() if s.model_name == model_name), None)
        if slot is None or slot.state != SlotState.READY or slot._loaded is None:
            raise KeyError("Image model is unavailable")
        if slot.model_type != DIFFUSERS_IMAGE:
            raise ValueError("Selected model does not support image generation")
        lock = self._get_device_lock(slot.device)
        if lock.busy:
            raise RuntimeError("Image runtime is busy")
        async with lock:
            yield slot._loaded.model

    @asynccontextmanager
    async def text_lease(self, model_name: str):
        """Hold the slot's device lease for one text generation.

        Unlike the other leases this one waits its turn, as text engines let
        requests do: one agent sends several at once. Cancel the caller to
        stop waiting. The caller keeps the lease until its generation worker
        has stopped.
        """
        slot = next((s for s in self.slots.values() if s.model_name == model_name), None)
        if slot is None or slot.state != SlotState.READY or slot._loaded is None:
            raise KeyError(model_name)
        if not slot._loaded.generates_text:
            raise ValueError("Selected model does not support text generation")
        async with self._get_device_lock(slot.device):
            # It may have been unloaded while this request waited.
            if slot.state != SlotState.READY or slot._loaded is None:
                raise KeyError(model_name)
            yield slot._loaded

    @asynccontextmanager
    async def video_lease(self, model_name: str):
        """Hold the slot's device lease for one video generation.

        Queued work is refused rather than waited for, matching image_lease.
        The caller keeps the lease until its generation worker has stopped.
        """
        slot = next((s for s in self.slots.values() if s.model_name == model_name), None)
        if slot is None or slot.state != SlotState.READY or slot._loaded is None:
            raise KeyError(model_name)
        if slot.model_type != DIFFUSERS_VIDEO:
            raise ValueError("Selected model does not support video generation")
        lock = self._get_device_lock(slot.device)
        if lock.busy:
            raise SlotConflict("runtime_busy", "Video runtime is busy")
        async with lock:
            yield slot._loaded.model

    @asynccontextmanager
    async def audio_lease(self, model_name: str, task: str):
        """Hold the slot's device lease for one transcription or synthesis.

        ``task`` is the speech task the caller needs (``speech-recognition``
        or ``speech-synthesis``); a slot loaded for the other is refused.
        Queued work is refused rather than waited for, matching image_lease.
        The caller keeps the lease until its worker has stopped.
        """
        slot = next((s for s in self.slots.values() if s.model_name == model_name), None)
        if slot is None or slot.state != SlotState.READY or slot._loaded is None:
            raise KeyError(model_name)
        if slot.model_type != task:
            raise ValueError(
                "Selected model does not support audio transcription"
                if task == "speech-recognition"
                else "Selected model does not generate speech"
            )
        lock = self._get_device_lock(slot.device)
        if lock.busy:
            raise SlotConflict("runtime_busy", "Audio runtime is busy")
        async with lock:
            yield slot._loaded

    @asynccontextmanager
    async def text_encoder_lease(self, model_name: str, kind: str):
        """Hold the slot's device lease for one embedding or rerank request.

        Queued work is refused rather than waited for, matching image_lease.
        """
        slot = next((s for s in self.slots.values() if s.model_name == model_name), None)
        if slot is None or slot.state != SlotState.READY or slot._loaded is None:
            raise KeyError(model_name)
        if slot.model_type != kind:
            operation = "embeddings" if kind == "text-embedding" else "rerank scores"
            raise ValueError(f"Selected model does not produce {operation}")
        lock = self._get_device_lock(slot.device)
        if lock.busy:
            raise SlotConflict("runtime_busy", "Text runtime is busy")
        async with lock:
            yield slot._loaded

    def _load_sync(
        self,
        model_path: str,
        device: torch.device,
        model_type: Optional[str],
        declarations: Optional[dict] = None,
    ) -> LoadedModel:
        """Synchronous model loading (runs in executor)."""
        from loaders import load_model

        model, tokenizer, detected_type = load_model(model_path, device, model_type, declarations)
        loaded = LoadedModel(
            model=model,
            tokenizer=tokenizer,
            device=device,
            model_type=detected_type,
        )
        if loaded.generates_text:
            try:
                require_runnable(loaded)
                # Read the chat template here, not on the event loop.
                _ = loaded.text
            except Exception as error:
                # Nobody gets this model, and the error's frames hold it.
                traceback.clear_frames(error.__traceback__)
                loaded.model = loaded.tokenizer = model = tokenizer = None
                gc.collect()
                if device.type == "cuda":
                    torch.cuda.empty_cache()
                raise
        return loaded

    async def _load_model(
        self,
        model_path: str,
        device: torch.device,
        model_type: Optional[str],
        declarations: Optional[dict] = None,
    ) -> LoadedModel:
        """Load a model without blocking the event loop."""
        return await asyncio.get_event_loop().run_in_executor(
            None, self._load_sync, model_path, device, model_type, declarations
        )

    async def unload(self, slot_id: str, wait_seconds: float = 0) -> None:
        """Unload a model from a slot.

        While its device computes, for whichever model, the unload is refused
        after ``wait_seconds``. The slot takes no new work meanwhile, and the
        unload has the device before any work that comes after it.
        """
        async with self._registry_lock:
            slot = self.slots.get(slot_id)
            if slot is None:
                raise KeyError(f"Slot not found: {slot_id}")
            if slot.state == SlotState.LOADING:
                raise SlotConflict("slot_loading", f"Cannot unload loading slot: {slot_id}")
            if slot.state == SlotState.ERROR and slot._loaded is None:
                # A failed load holds nothing on its device: release the slot
                # even while the device serves another model, so loading it
                # again can start and report its own outcome.
                del self.slots[slot_id]
                logger.info("Released failed slot %s (%s)", slot_id, slot.model_name)
                return
            lock = self._get_device_lock(slot.device)
            state = slot.state
            if state == SlotState.UNLOADING or (lock.busy and wait_seconds <= 0):
                raise SlotConflict("runtime_busy", "Cannot unload a model while its device is busy")
            slot.state = SlotState.UNLOADING

        try:
            await asyncio.wait_for(lock.acquire(), wait_seconds if lock.busy else None)
        except BaseException as error:
            # Nothing was freed, so the model is there as before.
            slot.state = state
            if isinstance(error, asyncio.TimeoutError):
                raise SlotConflict(
                    "runtime_busy", "Cannot unload a model while its device is busy"
                ) from None
            raise
        try:
            await self._free_slot(slot)
        finally:
            lock.release()

    async def _free_slot(self, slot: ModelSlot) -> None:
        """Free what a slot holds, with its device lease held."""
        slot_id = slot.slot_id
        try:
            if slot._loaded is not None:
                device = slot._loaded.device
                # Free model and tokenizer
                del slot._loaded.model
                del slot._loaded.tokenizer
                slot._loaded = None

                # Clear CUDA cache if applicable
                if device.type == "cuda":
                    torch.cuda.empty_cache()

            async with self._registry_lock:
                if self.slots.get(slot_id) is slot:
                    del self.slots[slot_id]
            logger.info("Model unloaded: %s (slot %s)", slot.model_name, slot_id)
        except EXPECTED_UNLOAD_ERRORS:
            await self._mark_slot_error(slot_id)
            logger.exception("Failed to unload slot %s", slot_id)
            raise
        except Exception:
            await self._mark_slot_error(slot_id)
            logger.exception("Unexpected failure while unloading slot %s", slot_id)
            raise

    def get_model_for_inference(self, model_name: str) -> Optional[LoadedModel]:
        """Get a loaded model by name for inference."""
        for slot in self.slots.values():
            if slot.model_name == model_name and slot.state == SlotState.READY and slot._loaded:
                return slot._loaded
        return None

    def list_model_names(self) -> list[str]:
        """List names of all ready models."""
        return [slot.model_name for slot in self.slots.values() if slot.state == SlotState.READY]

    def _active_slot_count(self) -> int:
        # One that waits to be unloaded holds its model, and may keep it.
        active = (SlotState.READY, SlotState.LOADING, SlotState.UNLOADING)
        return sum(1 for slot in self.slots.values() if slot.state in active)

    async def _mark_slot_error(self, slot_id: str) -> None:
        async with self._registry_lock:
            slot = self.slots.get(slot_id)
            if slot is not None:
                slot.state = SlotState.ERROR


def _estimate_model_ram(model: Any) -> Optional[int]:
    """Estimate RAM usage of a model in bytes."""
    try:
        total = sum(p.nelement() * p.element_size() for p in model.parameters())
        return total
    except (AttributeError, TypeError, RuntimeError):
        logger.debug("Failed to estimate model RAM usage", exc_info=True)
        return None
    except Exception:
        logger.exception("Unexpected error while estimating model RAM usage")
        return None
