"""Device-work ownership shared by the Diffusers image and video adapters."""

import logging

import torch

logger = logging.getLogger(__name__)


class GenerationCancelled(RuntimeError):
    """The worker has reached a cancellation checkpoint and stopped computing."""


def finish_device_work(device, failure: BaseException | None) -> None:
    """Wait for queued CUDA kernels before the caller releases the device lease.

    Non-CUDA runs have nothing to wait for. When a failure is already
    propagating, a synchronize error is logged rather than raised, so it cannot
    replace the original cause.
    """
    if not torch.cuda.is_available():
        return
    kind = getattr(device, "type", None) or str(device).split(":", 1)[0]
    if device is not None and kind != "cuda":
        return
    try:
        if device is None:
            torch.cuda.synchronize()
        else:
            torch.cuda.synchronize(device)
    except Exception:
        if failure is None:
            raise
        logger.warning("CUDA synchronize failed after an earlier failure", exc_info=True)


class SharedOffload:
    """Model CPU offload for pipelines built over the same modules.

    The hooks live on the modules, not on a pipeline, so the pipeline about to
    run installs its own first when another one ran last; each pipeline's
    ``maybe_free_model_hooks`` then re-arms its own after a call.
    """

    def __init__(self, device, armed):
        self.device = device
        # The pipeline whose hooks are installed on the shared modules.
        self._armed = armed

    def arm(self, pipeline) -> None:
        if getattr(self.device, "type", None) == "cpu" or self._armed is pipeline:
            return
        # Installing removes every other pipeline's hooks first, even when it fails.
        self._armed = None
        pipeline.enable_model_cpu_offload(device=self.device)
        self._armed = pipeline
