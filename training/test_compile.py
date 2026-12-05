"""--compile must refuse what it cannot run beside, and read a claim as the eager pass does.

The compiled comparison needs a card and Triton, so it is skipped where there is none.

python -m pytest test_compile.py
"""

from __future__ import annotations

import argparse
from typing import TYPE_CHECKING

import pytest
import torch
from transformers import BertConfig, BertModel

from train import ClaimReader, Passes, refuse_compile
from typed_calls import manual_seed, save_pretrained

if TYPE_CHECKING:
    from pathlib import Path


def test_compiling_without_a_card_is_refused() -> None:
    with pytest.raises(SystemExit, match="no"):
        refuse_compile(argparse.Namespace(compile=True, cuda_graphs=False), "cpu")


def test_compiling_beside_cuda_graphs_is_refused() -> None:
    with pytest.raises(SystemExit, match="pick one"):
        refuse_compile(argparse.Namespace(compile=True, cuda_graphs=True), "cuda")


def test_leaving_compile_off_refuses_nothing() -> None:
    refuse_compile(argparse.Namespace(compile=False, cuda_graphs=True), "cpu")


@pytest.mark.skipif(not torch.cuda.is_available(), reason="compiling builds kernels for a card")
def test_a_compiled_pass_reads_as_the_eager_one_does(tmp_path: Path) -> None:
    config = BertConfig(
        vocab_size=64,
        hidden_size=32,
        intermediate_size=64,
        num_hidden_layers=2,
        num_attention_heads=4,
        max_position_embeddings=64,
    )
    manual_seed(0)
    save_pretrained(BertModel(config), tmp_path)
    model = ClaimReader(str(tmp_path), 4).to("cuda").eval()
    ids = torch.randint(2, 64, (3, 12), device="cuda")
    mask = torch.ones_like(ids)
    eager = Passes(model, twice=False, aspects=False)
    compiled = torch.compile(eager, dynamic=False)
    for a, b in zip(eager(ids, mask), compiled(ids, mask), strict=True):
        assert torch.allclose(a, b, atol=1e-4)
    assert list(model.state_dict()) == list(ClaimReader(str(tmp_path), 4).state_dict())
