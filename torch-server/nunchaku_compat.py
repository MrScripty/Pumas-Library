"""Isolated bridges between Nunchaku classes and the installed Diffusers.

A Nunchaku checkpoint names its loading class in its own header
(``model_class``). Where the pinned Nunchaku release and the installed
Diffusers disagree on a class's call, a bridge here subclasses it. Bridges
are keyed on the declared library class, built only for that class, and
import their own symbols lazily, so a Diffusers change that breaks one
bridge refuses only checkpoints of that class, with the reason.
"""

from validation import ModelLoadRefusal


def _z_image(declared: type) -> type:
    """Bind Diffusers' Z-Image forward options by name.

    Nunchaku's ``NunchakuZImageTransformer2DModel.forward`` calls
    ``super().forward`` positionally, which predates Diffusers' ControlNet
    inputs. This bridge becomes unnecessary once Nunchaku passes those options
    by name: it is still positional in v1.2.1 (the pinned extra) and on
    ``main`` at 302e0e97 (2026-09-06).
    """
    from diffusers.models.transformers.transformer_z_image import ZImageTransformer2DModel
    from nunchaku.models.transformers.transformer_zimage import NunchakuZImageRopeHook

    class PumasNunchakuZImageTransformer(declared):
        def forward(self, x, t, cap_feats, patch_size=2, f_patch_size=1, return_dict=True):
            self.register_rope_hook(NunchakuZImageRopeHook())
            try:
                return ZImageTransformer2DModel.forward(
                    self,
                    x,
                    t,
                    cap_feats,
                    patch_size=patch_size,
                    f_patch_size=f_patch_size,
                    return_dict=return_dict,
                )
            finally:
                self.unregister_rope_hook()

    return PumasNunchakuZImageTransformer


# Bridges, by the Nunchaku class a checkpoint declares.
BRIDGES = {
    "NunchakuZImageTransformer2DModel": _z_image,
}


def declared_class(name: str, declared: type) -> type:
    """The class that loads a checkpoint declaring ``name`` (exported as ``declared``)."""
    bridge = BRIDGES.get(name)
    if bridge is None:
        return declared
    try:
        return bridge(declared)
    except ImportError as error:
        raise ModelLoadRefusal(
            f"{name} needs a compatibility bridge to the installed diffusers, which no longer "
            f"provides what it binds ({error}); install a Torch version whose diffusers and "
            "nunchaku agree"
        ) from None
