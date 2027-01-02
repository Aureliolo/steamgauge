"""A reader has to trace to a graph that answers what the model answers."""

from __future__ import annotations

import ast
import json
import shutil
from typing import TYPE_CHECKING

import numpy as np
import pytest
import torch

onnxruntime = pytest.importorskip("onnxruntime")
import onnx  # ruff: ignore[module-import-not-at-top-of-file] must follow the importorskip above
from onnx import TensorProto, helper, numpy_helper  # ruff: ignore[module-import-not-at-top-of-file] same reason
from transformers import (  # ruff: ignore[module-import-not-at-top-of-file] same reason
    Qwen3Config,
    Qwen3Model,
    XLMRobertaConfig,
    XLMRobertaModel,
)

from export import (  # ruff: ignore[module-import-not-at-top-of-file] same reason
    EXAMPLE,
    WEIGHT_ALIGNMENT,
    abstention_lines,
    crossed_the_line,
    full_precision_answers,
    gather_weights,
    load_graph,
    load_reader,
    most_claims_at_once,
    save_graph,
    trace_graph,
)
from train import ClaimReader  # ruff: ignore[module-import-not-at-top-of-file] same reason
from typed_calls import manual_seed, save_pretrained  # ruff: ignore[module-import-not-at-top-of-file] same reason

if TYPE_CHECKING:
    from collections.abc import Callable
    from pathlib import Path

    from transformers import PreTrainedModel


def saved(make: Callable[[], PreTrainedModel], path: Path) -> str:
    manual_seed(0)
    save_pretrained(make(), path)
    return str(path)


@pytest.fixture
def backbone(tmp_path: Path) -> str:
    config = Qwen3Config(
        vocab_size=64,
        hidden_size=32,
        intermediate_size=64,
        num_hidden_layers=2,
        num_attention_heads=4,
        num_key_value_heads=2,
        head_dim=8,
        max_position_embeddings=64,
    )
    return saved(lambda: Qwen3Model(config), tmp_path / "trunk")


@pytest.fixture
def encoder(tmp_path: Path) -> str:
    config = XLMRobertaConfig(
        vocab_size=64,
        hidden_size=32,
        intermediate_size=64,
        num_hidden_layers=2,
        num_attention_heads=4,
        max_position_embeddings=64,
    )
    return saved(lambda: XLMRobertaModel(config), tmp_path / "encoder")


@pytest.mark.parametrize(("trunk", "pooling"), [("backbone", "last"), ("encoder", "mean")])
def test_a_reader_traces_and_answers_what_the_model_answers(
    trunk: str, pooling: str, request: pytest.FixtureRequest, tmp_path: Path
) -> None:
    model = ClaimReader(request.getfixturevalue(trunk), 3, pooling=pooling).eval()
    traced = torch.randint(0, 64, (2, 6))
    graph = tmp_path / "model.onnx"
    trace_graph(model, traced, torch.ones_like(traced), graph, 17)
    session = onnxruntime.InferenceSession(str(graph), providers=["CPUExecutionProvider"])

    for width, lengths in ((6, [6, 3, 5, 1]), (11, [11, 2, 7]), (3, [3, 1])):
        ids = torch.randint(0, 64, (len(lengths), width))
        mask = torch.tensor([[1] * n + [0] * (width - n) for n in lengths])
        with torch.no_grad():
            wanted = model(ids, mask)[0].numpy()
        got = session.run(
            ["subject_logits"], {"input_ids": ids.numpy(), "attention_mask": mask.numpy()}
        )[0]
        assert np.allclose(wanted, got, atol=1e-4), f"{width} tokens"


def test_a_reader_with_an_aspect_head_traces_it_too(encoder: str, tmp_path: Path) -> None:
    model = ClaimReader(encoder, 3, pooling="mean", aspects=True).eval()
    traced = torch.randint(0, 64, (2, 6))
    graph = tmp_path / "model.onnx"
    trace_graph(model, traced, torch.ones_like(traced), graph, 17)
    session = onnxruntime.InferenceSession(str(graph), providers=["CPUExecutionProvider"])
    assert [output.name for output in session.get_outputs()][-1] == "aspect_logits"

    ids = torch.randint(0, 64, (3, 9))
    mask = torch.tensor([[1] * n + [0] * (9 - n) for n in (9, 4, 1)])
    with torch.no_grad():
        wanted = model(ids, mask)[3].numpy()
    got = session.run(
        ["aspect_logits"], {"input_ids": ids.numpy(), "attention_mask": mask.numpy()}
    )[0]
    assert got.shape == (3, 3, 4), "subjects by answers, for a batch it was not traced at"
    assert np.allclose(wanted, got, atol=1e-4)


@pytest.mark.parametrize(("trunk", "pooling"), [("backbone", "last"), ("encoder", "mean")])
def test_the_trace_leaves_the_model_as_it_found_it(
    trunk: str, pooling: str, request: pytest.FixtureRequest, tmp_path: Path
) -> None:
    model = ClaimReader(request.getfixturevalue(trunk), 3, pooling=pooling).eval()
    before = model.trunk
    ids = torch.randint(0, 64, (2, 4))
    trace_graph(model, ids, torch.ones_like(ids), tmp_path / "model.onnx", 17)
    assert model.trunk is before


def test_the_exporter_is_handed_a_path_it_can_write_weights_beside(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    handed: list[object] = []

    def record_path(_model: object, _args: object, f: object, **_kwargs: object) -> None:
        handed.append(f)

    monkeypatch.setattr(torch.onnx, "export", record_path)
    ids = torch.zeros((1, 1), dtype=torch.long)
    trace_graph(torch.nn.Identity(), ids, ids, tmp_path / "model.onnx", 17)
    assert handed == [str(tmp_path / "model.onnx")]


@pytest.mark.parametrize(("trunk", "pooling"), [("backbone", "last"), ("encoder", "mean")])
@pytest.mark.parametrize("stored", [torch.float32, torch.bfloat16])
def test_the_reference_answers_are_the_whole_model_in_full_precision(
    stored: torch.dtype,
    trunk: str,
    pooling: str,
    request: pytest.FixtureRequest,
    tmp_path: Path,
) -> None:
    backbone = request.getfixturevalue(trunk)
    trained = ClaimReader(backbone, 3, pooling=pooling)
    with torch.no_grad():
        for weight in trained.parameters():
            weight.add_(torch.randn_like(weight))
    torch.save({k: v.to(stored) for k, v in trained.state_dict().items()}, tmp_path / "model.bin")
    record = {"backbone": backbone, "subjects": ["a", "b", "c"], "pooling": pooling}
    whole = ClaimReader(backbone, 3, pooling=pooling)
    whole.load_state_dict(torch.load(tmp_path / "model.bin", map_location="cpu"))
    whole.eval()
    ids = torch.randint(0, 64, (3, 7))
    mask = torch.tensor([[1] * n + [0] * (7 - n) for n in (7, 4, 1)])

    loaded = load_reader(tmp_path, record)
    kept = {name: weight.clone() for name, weight in loaded.state_dict().items()}
    got = full_precision_answers(loaded, ids, mask)

    with torch.no_grad():
        assert np.array_equal(got, whole(ids, mask)[0].numpy())
    assert {weight.dtype for weight in loaded.parameters()} == {stored}
    for name, weight in loaded.state_dict().items():
        assert torch.equal(weight, kept[name]), name


def test_weights_gathered_into_one_file_answer_as_the_trace_did(
    backbone: str, tmp_path: Path
) -> None:
    model = ClaimReader(backbone, 3, pooling="last").eval()
    ids = torch.randint(0, 64, (2, 6))
    whole = tmp_path / "whole.onnx"
    trace_graph(model, ids, torch.ones_like(ids), whole, 17)
    traced = tmp_path / "traced"
    traced.mkdir()
    onnx.save(  # pyright: ignore[reportUnknownMemberType]  # onnx annotates its path as a bare PathLike
        load_graph(whole, weights=True),
        str(traced / "model.onnx"),
        save_as_external_data=True,
        all_tensors_to_one_file=False,
        size_threshold=0,
    )
    shipped = tmp_path / "shipped"
    shipped.mkdir()

    gather_weights(traced, shipped / "model.onnx")
    shutil.rmtree(traced)

    assert sorted(path.name for path in shipped.iterdir()) == ["model.onnx", "model.onnx.data"]
    starts = [
        int(entry.value)
        for tensor in load_graph(shipped / "model.onnx", weights=False).graph.initializer
        for entry in tensor.external_data
        if entry.key == "offset"
    ]
    assert starts
    assert all(start % WEIGHT_ALIGNMENT == 0 for start in starts)
    feed = {"input_ids": ids.numpy(), "attention_mask": np.ones_like(ids.numpy())}
    wanted = onnxruntime.InferenceSession(str(whole), providers=["CPUExecutionProvider"])
    got = onnxruntime.InferenceSession(
        str(shipped / "model.onnx"), providers=["CPUExecutionProvider"]
    )
    assert np.array_equal(
        wanted.run(["subject_logits"], feed)[0], got.run(["subject_logits"], feed)[0]
    )


@pytest.mark.parametrize(("trunk", "pooling"), [("backbone", "last"), ("encoder", "mean")])
def test_a_graph_says_how_many_claims_it_can_be_handed_at_once(
    trunk: str, pooling: str, request: pytest.FixtureRequest, tmp_path: Path
) -> None:
    model = ClaimReader(request.getfixturevalue(trunk), 3, pooling=pooling).eval()
    ids = torch.randint(0, 64, (2, 6))
    trace_graph(model, ids, torch.ones_like(ids), tmp_path / "model.onnx", 17)

    assert most_claims_at_once(tmp_path / "model.onnx") == (2**32 - 1) // (32 * 64)
    assert (2**32 - 1) // (2560 * 9728) == 172


def test_a_weight_reaching_its_product_through_a_transpose_still_counts(tmp_path: Path) -> None:
    weight = numpy_helper.from_array(np.zeros((6, 4), dtype=np.float32), "weight")
    graph = helper.make_graph(
        [
            helper.make_node("Transpose", ["weight"], ["turned"], perm=[1, 0]),
            helper.make_node("MatMul", ["x", "turned"], ["y"]),
        ],
        "g",
        [helper.make_tensor_value_info("x", TensorProto.FLOAT, [None, None, 4])],
        [helper.make_tensor_value_info("y", TensorProto.FLOAT, [None, None, 6])],
        [weight],
    )
    save_graph(helper.make_model(graph), tmp_path / "model.onnx")

    assert most_claims_at_once(tmp_path / "model.onnx") == (2**32 - 1) // 24


def test_claims_on_their_line_may_change_side_one_at_a_time_and_not_in_bulk() -> None:
    wanted = np.tile(np.array([[1.0, 0.0, 0.0]], dtype=np.float32), (40, 1))
    on_the_line = float(np.exp(1.0) / (np.exp(1.0) + 2.0))
    lines = [on_the_line, 0.5, 0.5]
    one = wanted.copy()
    one[0, 0] -= 1e-3
    crossed_the_line(wanted, one, lines, 0.25)
    every = wanted.copy()
    every[:, 0] -= 1e-3
    with pytest.raises(SystemExit, match="unsteady"):
        crossed_the_line(wanted, every, lines, 0.25)
    with pytest.raises(SystemExit, match="further than"):
        crossed_the_line(
            np.array([[4.0, 0.0]], dtype=np.float32),
            np.array([[0.1, 0.0]], dtype=np.float32),
            [0.6, 0.6],
            0.01,
        )


def test_the_example_on_the_card_is_python() -> None:
    ast.parse(EXAMPLE)


def test_the_figures_a_reader_carries_score_each_game_at_lines_fitted_without_it(
    tmp_path: Path,
) -> None:
    subjects = ["bugs", "story"]
    for fold, (app, scores, truth) in enumerate(((1, [3.0, 2.5], [0, 0]), (2, [1.2, 0.5], [0, 1]))):
        np.savez(
            tmp_path / f"cv-{fold}.npz",
            logits=np.array([[score, 0.0] for score in scores]),
            truth=np.array(truth),
            app_id=np.full(2, app),
            subjects=np.array(subjects),
            review_id=np.array([f"r{app}"] * 2),
            claim_index=np.arange(2),
        )
    data = tmp_path / "claims.jsonl"
    data.write_text(
        "".join(
            json.dumps(
                {
                    "text": "A point.",
                    "subject": "bugs",
                    "language": "english",
                    "app_id": app,
                    "review_id": f"r{app}",
                    "claim_index": index,
                }
            )
            + "\n"
            for app in (1, 2)
            for index in range(2)
        ),
        encoding="utf-8",
    )

    lines, _, carried = abstention_lines(str(tmp_path), str(data), subjects, 0.8, 1)

    assert lines == [round(float(1 / (1 + np.exp(-1.2))), 4), None]
    assert carried["coverage"] == 0.5
    assert carried["accuracy"] == 1.0
