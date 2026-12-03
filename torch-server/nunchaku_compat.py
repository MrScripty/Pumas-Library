"""Adapt Nunchaku classes to the installed Diffusers, keyed on the declared class.

A Nunchaku checkpoint names its loading class in its own header
(``model_class``). Where the pinned Nunchaku release and the installed
Diffusers disagree on a class's call, a subclass here bridges them; the key is
the declared library class, never a model.
"""

from diffusers.models.transformers.transformer_z_image import ZImageTransformer2DModel
from nunchaku import NunchakuZImageTransformer2DModel
from nunchaku.models.transformers.transformer_zimage import NunchakuZImageRopeHook


class PumasNunchakuZImageTransformer(NunchakuZImageTransformer2DModel):
    """Keep Nunchaku's packed rotary hooks and bind Diffusers options by name.

    Nunchaku 1.2's positional super-call predates Diffusers' ControlNet inputs.
    The pinned dependency pair otherwise shares the same Z-Image architecture.
    """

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


# Bridging subclasses, by the Nunchaku class a checkpoint declares.
COMPATIBLE_CLASSES = {
    "NunchakuZImageTransformer2DModel": PumasNunchakuZImageTransformer,
}


def declared_class(name: str, declared: type) -> type:
    """The class that loads a checkpoint declaring ``name`` (exported as ``declared``)."""
    return COMPATIBLE_CLASSES.get(name, declared)
