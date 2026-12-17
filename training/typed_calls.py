"""Typed wrappers for torch and transformers calls the libraries leave unannotated."""

from __future__ import annotations

from typing import TYPE_CHECKING, cast

import torch

if TYPE_CHECKING:
    from collections.abc import Callable
    from pathlib import Path

    from transformers import PreTrainedModel, PreTrainedTokenizerBase


def manual_seed(seed: int) -> None:
    torch.manual_seed(seed)  # pyright: ignore[reportUnknownMemberType]  # torch leaves the seed unannotated


def save_pretrained(owner: PreTrainedModel | PreTrainedTokenizerBase, path: Path) -> None:
    save = cast("Callable[[Path], object]", owner.save_pretrained)  # pyright: ignore[reportUnknownMemberType]  # transformers leaves the path and kwargs unparameterised
    save(path)
