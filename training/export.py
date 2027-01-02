"""Exports a trained run to ONNX, and refuses to believe it worked without checking.

An fp16 export can quietly disagree with the model it came from. Not by much, and not on
every input, which is exactly what makes it dangerous: the graph loads, the numbers look
plausible, and a category boundary has moved. So the export is followed by a parity check on
real claims, and a disagreement fails the run rather than printing a warning.

    python export.py --run runs/xlm-roberta-base-1788899000
"""

from __future__ import annotations

import argparse
import hashlib
import json
import multiprocessing
import os
import shutil
from concurrent.futures import ProcessPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any, cast, override

import numpy as np
import torch
from transformers import AutoTokenizer

import backbones
import claimdata
import sizes
from train import ClaimReader, Claims, Reading, TrunkLoad, macro_f1

if TYPE_CHECKING:
    from collections.abc import Iterable, Iterator, Sequence

    import numpy.typing as npt
    from onnx import GraphProto, ModelProto, TensorProto
    from torch.utils.hooks import RemovableHandle
    from transformers import PreTrainedTokenizerBase
    from transformers.modeling_outputs import BaseModelOutputWithPast

HERE = Path(__file__).resolve().parent

ACCURACY_URL = "https://github.com/Aureliolo/steamgauge/blob/main/docs/accuracy.md"

EXAMPLE = """import json

import numpy as np
import onnxruntime
from tokenizers import Tokenizer

reader = json.load(open("reader.json"))
tokenizer = Tokenizer.from_file("tokenizer.json")
tokenizer.enable_truncation(max_length=reader["max_tokens"])
session = onnxruntime.InferenceSession("model.onnx", providers=["CPUExecutionProvider"])


def softmax(logits):
    exp = np.exp(logits - logits.max())
    return exp / exp.sum()


def read(claim, review, language="english"):
    encoded = tokenizer.encode(claim, review)
    subject, polarity = session.run(
        ["subject_logits", "polarity_logits"],
        {
            "input_ids": np.array([encoded.ids], dtype=np.int64),
            "attention_mask": np.array([encoded.attention_mask], dtype=np.int64),
        },
    )
    subjects = softmax(subject[0])
    top = int(subjects.argmax())
    line = reader["language_thresholds"].get(language)
    if line is None or subjects[top] < max(line, reader["thresholds"][top]):
        return None
    return reader["subjects"][top], ["praise", "complaint", "neutral"][int(polarity[0].argmax())]


review = "Great game overall. The framerate drops whenever a fight starts, but I recommend it."
print(read("The framerate drops whenever a fight starts", review))"""

DEFAULT_MAX_TOKENS = 128

Record = dict[str, Any]

CHECK_BATCH = 32

TRACE_CLAIMS = 8

BULK_FRACTION = 20

COPY_CHUNK = 64 * 1024 * 1024

# DirectML refuses a tensor of this many elements or more.
DIRECTML_ELEMENTS = 2**32

MATRIX_DIMS = 2

COIN_FACTOR = 2.0

READER_NAME = "Game Review Reader"

TOLERANCE = 2e-3

HALF_TOLERANCE = 2.3e-2

HALF_LINE_ROOM = 2.5e-1


class LengthFree(torch.nn.Module):
    def __init__(self, trunk: torch.nn.Module) -> None:
        super().__init__()
        self.trunk = trunk

    @override
    def forward(
        self, input_ids: torch.Tensor, attention_mask: torch.Tensor
    ) -> BaseModelOutputWithPast:
        steps = torch.cumsum(torch.ones_like(attention_mask), dim=1)
        positions = steps - 1
        causal = steps[:, None, :] <= steps[:, :, None]
        allowed = (causal & attention_mask[:, None, :].bool())[:, None, :, :]
        return self.trunk(
            input_ids=input_ids,
            attention_mask=allowed,
            position_ids=positions,
            cache_position=positions[0],
        )


def trace_graph(
    model: torch.nn.Module,
    input_ids: torch.Tensor,
    attention_mask: torch.Tensor,
    path: Path,
    opset: int,
) -> None:
    readers: list[Any] = [
        module
        for module in model.modules()
        if isinstance(trunk := getattr(module, "trunk", None), torch.nn.Module)
        and any(getattr(layer, "is_causal", False) is True for layer in trunk.modules())
    ]
    for reader in readers:
        reader.trunk.config.use_cache = False
        reader.trunk = LengthFree(reader.trunk)
    outputs = ["subject_logits", "polarity_logits", "pooled"]
    if any(getattr(module, "aspects", None) is not None for module in model.modules()):
        outputs.append("aspect_logits")
    try:
        torch.onnx.export(  # pyright: ignore[reportUnknownMemberType]  # torch leaves ScriptFunction generics unknown
            model,
            (input_ids, attention_mask),
            # A string, never a Path: the tracing exporter takes anything else for a stream,
            # and writes weights over 2 GB beside the graph in the directory a string names.
            os.fspath(path),
            input_names=["input_ids", "attention_mask"],
            output_names=outputs,
            dynamic_axes={
                "input_ids": {0: "batch", 1: "tokens"},
                "attention_mask": {0: "batch", 1: "tokens"},
                **{name: {0: "batch"} for name in outputs},
            },
            opset_version=opset,
            # Not the dynamo exporter: its graph uses operators ONNX Runtime's CUDA provider lacks,
            # and partitions the model with host copies at every boundary.
            dynamo=False,
        )
    finally:
        for reader in readers:
            reader.trunk = reader.trunk.trunk


class InFullPrecisionOut(torch.nn.Module):
    def __init__(self, inner: torch.nn.Module) -> None:
        super().__init__()
        self.inner = inner

    @override
    def forward(self, input_ids: torch.Tensor, attention_mask: torch.Tensor) -> tuple[Any, ...]:
        return tuple(read.float() for read in self.inner(input_ids, attention_mask))


def load_reader(run: Path, record: Record) -> ClaimReader:
    model = ClaimReader(
        record["backbone"],
        len(record["subjects"]),
        pooling=record.get("pooling", "mean"),
        aspects=bool(record.get("aspects")),
        load=TrunkLoad(pretrained=False),
    )
    trained = torch.load(run / "model.bin", map_location="cpu", weights_only=True)
    model.load_state_dict(trained, assign=True)
    del trained
    empty = [name for name, weight in model.named_parameters() if weight.is_meta]
    if empty:
        msg = f"{run} holds no weights for {', '.join(empty[:5])}. Not exporting it."
        raise SystemExit(msg)
    return model.eval()


@torch.no_grad()
def full_precision_answers(
    model: torch.nn.Module, input_ids: torch.Tensor, attention_mask: torch.Tensor
) -> npt.NDArray[np.float32]:
    configs, caching = _stop_caching(model)
    widener = _Widener()
    hooks, whole = widener.attach(model)
    for module in whole:
        widener.widen(module)
    try:
        return _answers_in_batches(model, input_ids, attention_mask)
    finally:
        for hook in hooks:
            hook.remove()
        for module in whole:
            widener.narrow(module)
        _restore_caching(configs, caching)


def _stop_caching(model: torch.nn.Module) -> tuple[list[Any], list[Any]]:
    configs: list[Any] = [module.config for module in model.modules() if hasattr(module, "config")]
    caching = [getattr(config, "use_cache", None) for config in configs]
    for config in configs:
        if hasattr(config, "use_cache"):
            config.use_cache = False
    return configs, caching


def _restore_caching(configs: list[Any], caching: list[Any]) -> None:
    for config, cached in zip(configs, caching, strict=True):
        if cached is not None:
            config.use_cache = cached


def _answers_in_batches(
    model: torch.nn.Module, input_ids: torch.Tensor, attention_mask: torch.Tensor
) -> npt.NDArray[np.float32]:
    return np.concatenate(
        [
            model(input_ids[at : at + CHECK_BATCH], attention_mask[at : at + CHECK_BATCH])[0]
            .float()
            .numpy()
            for at in range(0, len(input_ids), CHECK_BATCH)
        ]
    )


class _Widener:
    def __init__(self) -> None:
        self.stored: dict[torch.nn.Parameter, torch.dtype] = {}

    def widen(self, module: torch.nn.Module, _inputs: object = None) -> None:
        for weight in module.parameters(recurse=False):
            if weight.is_floating_point() and weight.dtype != torch.float32:
                self.stored[weight] = weight.dtype
                weight.data = weight.data.float()

    def narrow(
        self, module: torch.nn.Module, _inputs: object = None, _output: object = None
    ) -> None:
        for weight in module.parameters(recurse=False):
            if weight in self.stored:
                weight.data = weight.data.to(self.stored.pop(weight))

    def attach(self, model: torch.nn.Module) -> tuple[list[RemovableHandle], list[torch.nn.Module]]:
        trunk = getattr(model, "trunk", None)
        layered: set[torch.nn.Module] = (
            set(trunk.modules()) if isinstance(trunk, torch.nn.Module) else set()
        )
        whole = [module for module in model.modules() if module not in layered]
        hooks: list[RemovableHandle] = [
            hook
            for module in layered
            if any(True for _ in module.parameters(recurse=False))
            for hook in (
                module.register_forward_pre_hook(self.widen),
                module.register_forward_hook(self.narrow),
            )
        ]
        return hooks, whole


def load_graph(path: Path, *, weights: bool) -> ModelProto:
    import onnx  # ruff: ignore[import-outside-top-level] heavy optional dependency, loaded only when a graph is read

    # onnx annotates its path parameter as a bare PathLike.
    return onnx.load(str(path), load_external_data=weights)  # pyright: ignore[reportUnknownMemberType]


def save_graph(model: ModelProto, path: Path) -> None:
    import onnx  # ruff: ignore[import-outside-top-level] heavy optional dependency, loaded only when a graph is written

    # onnx annotates its path parameter as a bare PathLike.
    onnx.save(model, str(path))  # pyright: ignore[reportUnknownMemberType]


@dataclass(frozen=True)
class GraphOptions:
    fp16: bool
    external_data: bool
    opset: int


def build_graph(
    run: Path,
    record: Record,
    input_ids: torch.Tensor,
    attention_mask: torch.Tensor,
    options: GraphOptions,
) -> npt.NDArray[np.float32]:
    fp16 = options.fp16
    external_data = options.external_data
    opset = options.opset
    model = load_reader(run, record)
    wanted = full_precision_answers(model, input_ids, attention_mask)

    exported = InFullPrecisionOut(model.half()).eval() if fp16 else model.float()

    # Traced on a handful, not the whole check batch: the batch axis is dynamic, so the graph
    # is the same, and a large batch crashes the exporter.
    graph = run / "model.onnx"
    traced = run / "traced"
    shutil.rmtree(traced, ignore_errors=True)
    traced.mkdir()
    trace_graph(
        exported,
        input_ids[:TRACE_CLAIMS],
        attention_mask[:TRACE_CLAIMS],
        traced / "model.onnx",
        opset,
    )
    del exported, model

    for stray in graph.parent.glob("model.onnx.data*"):
        stray.unlink()
    if external_data:
        gather_weights(traced, graph)
    else:
        save_graph(load_graph(traced / "model.onnx", weights=True), graph)
    shutil.rmtree(traced)
    return wanted


def most_claims_at_once(graph: Path) -> int | None:
    model = load_graph(graph, weights=False)
    weight_sizes = {
        tensor.name: int(np.prod(tensor.dims))
        for tensor in model.graph.initializer
        if len(tensor.dims) == MATRIX_DIMS
    }
    for node in model.graph.node:
        if node.op_type == "Transpose" and node.input[0] in weight_sizes:
            weight_sizes[node.output[0]] = weight_sizes[node.input[0]]
    largest = max(
        (
            weight_sizes.get(node.input[1], 0)
            for node in model.graph.node
            if node.op_type == "MatMul" and len(node.input) > 1
        ),
        default=0,
    )
    return (DIRECTML_ELEMENTS - 1) // largest if largest else None


# ONNX Runtime maps a weight from the file only when it starts on the allocation granularity
# (64 KiB on Windows), and otherwise copies it into memory.
WEIGHT_ALIGNMENT = 64 * 1024


def _tensors(graph: GraphProto) -> Iterator[TensorProto]:
    yield from graph.initializer
    for node in graph.node:
        for attribute in node.attribute:
            if attribute.HasField("t"):
                yield attribute.t
            yield from attribute.tensors
            if attribute.HasField("g"):
                yield from _tensors(attribute.g)
            for inner in attribute.graphs:
                yield from _tensors(inner)


def gather_weights(traced: Path, graph: Path) -> None:
    import onnx  # ruff: ignore[import-outside-top-level] heavy optional dependency, loaded only when a graph is written
    from onnx.external_data_helper import ExternalDataInfo  # ruff: ignore[import-outside-top-level] same dependency

    model = load_graph(traced / "model.onnx", weights=False)
    at = 0
    with (graph.parent / "model.onnx.data").open("wb") as out:
        for tensor in _tensors(model.graph):
            if tensor.data_location != onnx.TensorProto.EXTERNAL:
                continue
            info = ExternalDataInfo(tensor)
            at += -at % WEIGHT_ALIGNMENT
            out.seek(at)
            with (traced / info.location).open("rb") as source:
                source.seek(info.offset or 0)
                length = info.length or os.fstat(source.fileno()).st_size - (info.offset or 0)
                left = length
                while left:
                    chunk = source.read(min(left, COPY_CHUNK))
                    if not chunk:
                        msg = f"{info.location} ends {left:,} bytes short"
                        raise SystemExit(msg)
                    out.write(chunk)
                    left -= len(chunk)
            # By hand: onnx's own setter wants the weight in memory, which is what this avoids.
            del tensor.external_data[:]
            for key, value in (("location", "model.onnx.data"), ("offset", at), ("length", length)):
                entry = tensor.external_data.add()
                entry.key, entry.value = key, str(value)
            at += length
    save_graph(model, graph)


def rule_fingerprint(
    threshold: float,
    subjects: Sequence[str],
    lines: Sequence[float | None] | None,
    by_language: dict[str, float | None] | None,
) -> str:
    digest = hashlib.sha256()
    digest.update(f"{threshold:.6f}\n".encode())
    for name, line in zip(subjects, lines or [], strict=False):
        digest.update(f"subject/{name}/{'' if line is None else f'{line:.6f}'}\n".encode())
    languages = by_language or {}
    for name in sorted(languages):
        language_line = languages[name]
        digest.update(
            f"language/{name}/{'' if language_line is None else f'{language_line:.6f}'}\n".encode()
        )
    return digest.hexdigest()[:16]


BASE_LICENCES = {
    "intfloat/multilingual-e5-large-instruct": "MIT",
    "intfloat/multilingual-e5-small": "MIT",
    "intfloat/multilingual-e5-base": "MIT",
    "Qwen/Qwen3-Embedding-4B": "Apache-2.0",
}


def front_matter(fields: Record) -> list[str]:
    out = ["---"]
    for key, value in fields.items():
        if isinstance(value, list):
            out += [f"{key}:", *(f"- {one}" for one in cast("list[Any]", value))]
        else:
            out.append(f"{key}: {value}")
    return [*out, "---", ""]


def answered_languages(run: Path) -> list[str]:
    reader = json.loads((run / "reader.json").read_text(encoding="utf-8"))
    names = sizes.language_names()
    lines: dict[str, float | None] = reader.get("language_thresholds") or {}
    codes = {names[name][0].split("-")[0] for name, line in lines.items() if line is not None}
    return sorted(codes)


def _percent(value: float) -> str:
    return f"{value:.1%}"


def _results(record: Record, reader: Record, run: Path) -> list[str]:
    held_out = record.get("test", record["validation"])
    claims = f"{record['claims']['test']:,}"
    rows = [
        (
            "Subject accuracy, held-out games, every claim answered",
            _percent(held_out.get("accuracy", 0)),
            claims,
        ),
        (
            "Subject macro F1, held-out games, every claim answered",
            _percent(held_out.get("macro_f1", 0)),
            claims,
        ),
        (
            "Polarity macro F1, held-out games, every claim answered",
            _percent(held_out.get("polarity_macro_f1", 0)),
            claims,
        ),
        (
            "Calibration error, held-out games (lower is better)",
            _percent(held_out.get("calibration_error", 0)),
            claims,
        ),
        (
            "Risk-coverage area, held-out games (lower is better)",
            _percent(held_out.get("aurc", 0)),
            claims,
        ),
    ]
    shipped = reader.get("held_out")
    if shipped:
        total = f"{shipped['claims']:,}"
        rows += [
            (
                "Share of claims answered, out of fold, with the thresholds",
                f"{shipped['coverage']:.0%}",
                total,
            ),
            (
                "Subject accuracy, out of fold, with the thresholds",
                _percent(shipped["accuracy"]),
                total,
            ),
            (
                "Subject macro F1, out of fold, with the thresholds",
                _percent(shipped["macro_f1"]),
                total,
            ),
        ]
    size = next((one for one in sizes.load()["sizes"] if one["run"] == run.name), None)
    for person in size["people"] if size else []:
        low, high = person["interval"]
        share = f"{person['right'] / person['answered']:.1%} ({low}% to {high}%)"
        count = f"{person['answered']:,} answered of {person['claims']:,}"
        who = sizes.people_names()[person["who"]]
        label = f"Names the subject {who} chose, {person['language']}"
        rows.append((label, share, count))
    return [
        "| Measure | Result | Claims |",
        "|---|---|---|",
        *(f"| {name} | {result} | {count} |" for name, result, count in rows),
    ]


def _limits(record: Record, reader: Record) -> list[str]:
    names = sizes.language_names()
    lines: dict[str, float | None] = reader.get("language_thresholds") or {}
    silent = sorted(
        names[name][1] for name, line in lines.items() if line is None and name in names
    )
    weakest = sorted(
        record.get("test", record["validation"])["per_subject"].items(),
        key=lambda pair: pair[1]["f1"],
    )[:5]
    pair = next(row for row in sizes.people_agreement() if row["against"] is None)
    pair_names = sizes.agreement_label(pair)
    weak = [
        f"{name.replace('_', ' ')} ({'never right, ' if row['f1'] == 0 else ''}F1 {row['f1']:.0%})"
        for name, row in weakest
    ]
    return [
        "The training labels were written by Claude models from a category sheet.",
        f"{pair_names} agree with each other on {pair['agreement']:.1%} of the {pair['claims']}",
        "claims both answered, about two in three, so the rows against people are the figures to",
        "trust. The",
        f"[accuracy page]({ACCURACY_URL}) has the full comparison.",
        "",
        "The weakest subjects are " + ", ".join(weak) + ".",
        *(["", "The reader gives no answers in " + ", ".join(silent) + "."] if silent else []),
    ]


def model_card(
    run: Path,
    metadata: Record | None = None,
    title: str = READER_NAME,
    answers: list[str] | None = None,
) -> str:
    record = json.loads((run / "run.json").read_text(encoding="utf-8"))
    reader = json.loads((run / "reader.json").read_text(encoding="utf-8"))
    subjects = reader["subjects"]
    base = record["backbone"]
    base_licence = BASE_LICENCES.get(base)
    marked = reader.get("headset_marker")
    return "\n".join(
        [
            *(front_matter(metadata) if metadata else []),
            f"# {title}",
            "",
            f"Classifies one claim from a Steam review: which of {len(subjects)} subjects it is",
            "about, and whether it is praise, a complaint or neutral. Fine-tuned from",
            f"`{base}`. Part of",
            "[SteamGauge](https://github.com/Aureliolo/steamgauge).",
            "",
            "## Use",
            "",
            "- `model.onnx` takes `input_ids` and `attention_mask` for a pair tokenised with",
            (
                "  `tokenizer.json`: the claim, then the text of its review around it, at most "
                f"{reader.get('max_tokens', DEFAULT_MAX_TOKENS)} tokens."
            ),
            *(
                [
                    "  For a game played only in a VR headset, the review text starts with",
                    '  "Played in a VR headset."',
                ]
                if marked
                else []
            ),
            f"- It returns `subject_logits` ({len(subjects)}, in the order of `subjects` in",
            "  `reader.json`), `polarity_logits` (praise, complaint, neutral) and `pooled`.",
            "- `reader.json` holds the confidence each subject (`thresholds`) and each language",
            "  (`language_thresholds`) needs before the reader answers. A claim gets an answer",
            "  when its top subject's probability clears both thresholds. A language with no",
            "  threshold, or missing from the list, gets no answers.",
            "",
            "Subjects: " + ", ".join(f"`{name}`" for name in subjects) + ".",
            "",
            "## Results",
            "",
            *_results(record, reader, run),
            "",
            "Held-out games are games the reader never trained on. Out of fold means every",
            "game is scored by a reader trained without it. "
            + " and ".join(sizes.people_names().values())
            + " named the subject",
            "of claims without seeing a label. A reader is scored only on claims in its list,",
            "so answers on claims the list does not hold are left out.",
            "",
            *([*answers, ""] if answers else []),
            *(
                [
                    "## Sizes",
                    "",
                    sizes.table(sizes.load()),
                    "",
                    f"What each figure was measured on is on the [accuracy page]({ACCURACY_URL}).",
                    "",
                ]
                if sizes.SIZES.is_file()
                else []
            ),
            "## How to run",
            "",
            "Needs `onnxruntime`, `tokenizers` and `numpy`. Run it from the folder holding the",
            "files of this repository.",
            "",
            "```python",
            EXAMPLE,
            "```",
            "",
            "## Training",
            "",
            f"{record['claims']['train']:,} labelled claims, "
            f"with {record['claims']['validation']:,} more for validation"
            + (
                f", from [`{dataset}`](https://huggingface.co/datasets/{dataset})"
                if (dataset := next(iter((metadata or {}).get("datasets", [])), None))
                else ""
            )
            + (
                f", and a larger reader's answers on {pooled:,} unlabelled claims from the same"
                " games' reviews, which are not published"
                if (pooled := record.get("pool_claims"))
                else ""
            )
            + f". SteamGauge commit `{record['git_sha'][:12]}`.",
            "",
            "## Limits",
            "",
            *_limits(record, reader),
            "",
            "## Licence",
            "",
            "Apache-2.0." + (f" Base model `{base}`: {base_licence}." if base_licence else ""),
            "",
        ]
    )


def sample_claims(
    path: Path, count: int, record: Record, tokenizer: PreTrainedTokenizerBase
) -> list[Any]:
    claims = claimdata.load(path)
    step = max(1, len(claims) // count)
    drawn = claims[::step][:count]

    cut = Claims(
        drawn,
        tokenizer,
        record["subjects"],
        Reading.recorded(record, record["max_length"]),
    )
    pairs = [cut.pair(at) for at in range(len(drawn))]
    return [one[0] if len(one) == 1 else one for one in pairs]


def crossed_the_line(
    wanted: npt.NDArray[np.float32],
    got: npt.NDArray[np.float32],
    lines: Sequence[float | None],
    allowed: float,
) -> None:

    def speaks(
        scores: npt.NDArray[np.float32],
    ) -> tuple[npt.NDArray[np.intp], npt.NDArray[np.bool_], npt.NDArray[np.float64]]:
        shifted = scores - scores.max(axis=1, keepdims=True)
        probability = np.exp(shifted) / np.exp(shifted).sum(axis=1, keepdims=True)
        best = probability.argmax(axis=1)
        at = np.array([np.inf if lines[b] is None else lines[b] for b in best])
        confidence = probability.max(axis=1)
        return best, confidence >= at, np.abs(confidence - at)

    chose, was, room = speaks(wanted)
    also, now, _ = speaks(got)
    agreed = chose == also
    moved = (was != now) & agreed
    decided = int((moved & (room > allowed)).sum())
    near = int((moved & (room <= allowed)).sum())
    print(
        f"           {decided + near:,} of {int(agreed.sum()):,} claims change side, "
        f"{near:,} of them sitting on the line"
    )
    if decided:
        msg = (
            f"{decided:,} claims are answered by one graph and declined by the other, each from "
            f"further than {allowed:.2e} off its line. The lines were drawn against the model "
            f"and are shipped against the graph. Not shipping this."
        )
        raise SystemExit(msg)
    if near > int(agreed.sum()) // BULK_FRACTION:
        msg = (
            f"{near:,} of {int(agreed.sum()):,} claims change side, every one within {allowed:.2e} "
            f"of its line, but a graph this unsteady about when to speak is not the model. Not "
            f"shipping this."
        )
        raise SystemExit(msg)


def aspect_lines(oof: str, subjects: list[str], min_precision: float) -> list[float | None] | None:
    parts = [np.load(path, allow_pickle=False) for path in sorted(Path(oof).glob("cv-*.npz"))]
    if not parts or any("aspect_logits" not in part for part in parts):
        return None
    theirs = [str(name) for name in parts[0]["subjects"]]
    if any([str(name) for name in part["subjects"]] != theirs for part in parts):
        msg = "the folds do not list their subjects in one order"
        raise SystemExit(msg)
    if sorted(theirs) != sorted(subjects):
        msg = "the folds and this run do not know the same subjects"
        raise SystemExit(msg)
    logits = np.concatenate([part["aspect_logits"] for part in parts])
    truth = np.concatenate([part["aspect_truth"] for part in parts]) > 0
    known = np.concatenate([part["aspect_known"] for part in parts])
    first = np.concatenate([part["logits"] for part in parts]).argmax(axis=1)
    beside = known.copy()
    beside[np.arange(len(first)), first] = False
    shifted = np.exp(logits - logits.max(axis=-1, keepdims=True))
    covered = 1.0 - shifted[..., 0] / shifted.sum(axis=-1)
    lines: list[float | None] = []
    for name in subjects:
        at = theirs.index(name)
        sure, said = covered[beside[:, at], at], truth[beside[:, at], at]
        order = np.argsort(-sure)
        hits = np.cumsum(said[order])
        precision = hits / np.arange(1, len(order) + 1)
        keeps = np.nonzero((precision >= min_precision) & said[order])[0]
        lines.append(float(sure[order][keeps[-1]]) if len(keeps) else None)
    return lines


def abstention_lines(
    oof: str, data: str, subjects: list[str], min_accuracy: float, min_claims: int
) -> tuple[list[float | None], dict[str, float | None], Record]:
    # confidence imports ONNX Runtime at module start, so it loads only when lines are fitted.
    from confidence import most_coverage, pooled_folds, softmax  # ruff: ignore[import-outside-top-level]

    logits, truth, app_ids, theirs = pooled_folds(Path(oof).glob("*.npz"))
    if sorted(theirs) != sorted(subjects):
        msg = "the folds and this run do not know the same subjects"
        raise SystemExit(msg)

    probabilities = softmax(logits)
    predicted = probabilities.argmax(axis=1)
    confidence = probabilities.max(axis=1)
    correct = (predicted == truth).astype(float)

    spoken = languages_of(Path(oof).glob("*.npz"), data)
    named = np.array([subjects.index(theirs[int(one)]) for one in predicted])

    def fit(rows: npt.NDArray[np.bool_]) -> tuple[list[float | None], dict[str, float | None]]:
        lines: list[float | None] = []
        for name in subjects:
            mine = rows & (predicted == theirs.index(name))
            line = (
                most_coverage(confidence[mine], correct[mine], min_accuracy) if mine.any() else None
            )
            lines.append(None if line is None else round(float(line), 4))
        by_language: dict[str, float | None] = {}
        heard: list[str] = sorted(set(spoken[rows].tolist()))
        for name in heard:
            if not name:
                continue
            mine = rows & (spoken == name)
            if int(mine.sum()) < min_claims:
                by_language[name] = None
                continue
            line = most_coverage(confidence[mine], correct[mine], min_accuracy)
            by_language[name] = None if line is None else round(float(line), 4)
        return lines, by_language

    answered = np.zeros(len(truth), dtype=bool)
    for game in set(app_ids.tolist()):
        held = app_ids == game
        lines, by_language = fit(~held)
        at = np.array([np.inf if line is None else line for line in lines], dtype=float)
        spoken_at = np.array(
            [np.inf if by_language.get(name) is None else by_language[name] for name in spoken],
            dtype=float,
        )
        answered |= held & (confidence >= at[named]) & (confidence >= spoken_at)

    lines, by_language = fit(np.ones(len(truth), dtype=bool))
    carried = {
        "games": len(set(app_ids.tolist())),
        "claims": len(truth),
        "coverage": float(answered.mean()),
        "accuracy": float(correct[answered].mean()) if answered.any() else 0.0,
        "macro_f1": macro_f1(truth[answered], predicted[answered], theirs)[0],
        "measured_on": "out-of-fold",
    }
    return lines, by_language, carried


def languages_of(paths: Iterable[Path], data: str) -> npt.NDArray[np.str_]:
    parts = [np.load(path, allow_pickle=False) for path in sorted(paths)]
    review_ids = np.concatenate([part["review_id"] for part in parts])
    claim_index = np.concatenate([part["claim_index"] for part in parts])
    labelled = {(claim.review_id, claim.claim_index): claim for claim in claimdata.load(Path(data))}
    beside = [
        labelled.get((str(rid), int(at))) for rid, at in zip(review_ids, claim_index, strict=True)
    ]
    return np.array([one.language if one else "" for one in beside])


def _parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", required=True)
    parser.add_argument("--data", default=str(HERE / "data" / "claims.jsonl"))
    parser.add_argument("--opset", type=int, default=17)
    parser.add_argument("--check", type=int, default=256)
    parser.add_argument(
        "--categories",
        default="",
        help="which categories these labels were made against; the build's own when empty",
    )
    parser.add_argument(
        "--fp16",
        action="store_true",
        help="export half precision: half the download, and roughly half the arithmetic over "
        "millions of claims. Checked against the full-precision model like any other export.",
    )
    parser.add_argument(
        "--lines-from",
        default=None,
        help="a directory of cross-validation fold logits (`train.py --save-logits`), from "
        "which to draw one abstention threshold per subject and one per language. One threshold "
        "keeps the promise on average and breaks it both subject by subject and language by "
        "language; a claim answers only when it clears both of its lines, and a subject or a "
        "language no threshold can make reliable is declined outright. Without this the reader "
        "carries the one threshold it always has.",
    )
    parser.add_argument(
        "--external-data",
        action="store_true",
        help="keep the weights in model.onnx.data beside the graph instead of inside it. A "
        "protobuf cannot hold more than 2 GB, so a reader above about a billion parameters in "
        "half precision cannot be one file; such a reader is two files, and whatever pins it "
        "has to pin both.",
    )
    parser.add_argument("--min-accuracy", type=float, default=0.75)
    parser.add_argument(
        "--min-language-claims",
        type=int,
        default=100,
        help="a language with fewer out-of-fold claims than this declines every claim rather "
        "than being given a line. Below a hundred the interval on a fitted line is wider than "
        "the promise it is meant to keep, and pooling instead put Indonesian on an English line "
        "and had it answer eight claims at a third right.",
    )
    return parser.parse_args()


def _run_directory(name: str) -> Path:
    run = Path(name)
    if not run.is_absolute() and not run.joinpath("run.json").is_file():
        run = HERE / name
    return run


def _encode_claims(
    args: argparse.Namespace, record: Record, tokenizer: PreTrainedTokenizerBase
) -> tuple[list[Any], torch.Tensor, torch.Tensor]:
    texts = sample_claims(Path(args.data), args.check, record, tokenizer)
    encoded = tokenizer(
        [pair[0] for pair in texts] if record.get("context") else texts,
        [pair[1] for pair in texts] if record.get("context") else None,
        truncation=True,
        max_length=record["max_length"],
        padding=True,
        return_tensors="pt",
    )
    input_ids = cast("torch.Tensor", encoded["input_ids"])
    attention_mask = cast("torch.Tensor", encoded["attention_mask"])
    return texts, input_ids, attention_mask


def _build_apart(
    run: Path,
    record: Record,
    encoded: tuple[torch.Tensor, torch.Tensor],
    options: GraphOptions,
) -> npt.NDArray[np.float32]:
    # The tracer keeps what it traced, so the trace runs in a process of its own and the parity
    # session opens after it ends.
    with ProcessPoolExecutor(1, mp_context=multiprocessing.get_context("spawn")) as apart:
        return apart.submit(build_graph, run, record, encoded[0], encoded[1], options).result()


def _answers_on(
    graph: Path, provider: str, ids: npt.NDArray[np.int64], mask: npt.NDArray[np.int64]
) -> npt.NDArray[np.float32]:
    import onnxruntime  # ruff: ignore[import-outside-top-level] heavy optional dependency, loaded after the build ends

    session = onnxruntime.InferenceSession(str(graph), providers=[provider])
    # ONNX Runtime accepts a provider it does not have and quietly runs somewhere else, so
    # whatever ran the check says so.
    ran_on = session.get_providers()[0]
    print(f"parity asked on {ran_on}")
    if ran_on != provider:
        print(f"  not {provider}, which is where this part of the check belongs")
    batches: list[npt.NDArray[np.float32]] = []
    for at in range(0, len(ids), CHECK_BATCH):
        width = int(mask[at : at + CHECK_BATCH].sum(axis=1).max())
        batches.append(
            session.run(
                ["subject_logits"],
                {
                    "input_ids": ids[at : at + CHECK_BATCH, :width],
                    "attention_mask": mask[at : at + CHECK_BATCH, :width],
                },
            )[0]
        )
    return np.concatenate(batches).astype(np.float32)


def _check_parity(
    graph: Path,
    wanted: npt.NDArray[np.float32],
    encoded: tuple[torch.Tensor, torch.Tensor],
    *,
    fp16: bool,
) -> npt.NDArray[np.float32]:
    ids: npt.NDArray[np.int64] = encoded[0].numpy()
    mask: npt.NDArray[np.int64] = encoded[1].numpy()
    widths = {
        int(mask[at : at + CHECK_BATCH].sum(axis=1).max()) for at in range(0, len(ids), CHECK_BATCH)
    }
    print(f"parity asked at {len(widths):,} lengths, traced at {ids.shape[1]:,}")
    allowed = HALF_TOLERANCE * float(np.abs(wanted).max()) if fp16 else TOLERANCE

    faithful = _answers_on(graph, "CPUExecutionProvider", ids, mask)
    drift = float(np.abs(wanted - faithful).max())
    print(f"parity: the graph drifts {drift:.2e} from the model, allowed {allowed:.2e}")
    if drift > allowed:
        msg = (
            f"the exported graph is not the model it came from ({drift:.2e} > {allowed:.2e} "
            f"on the processor's kernels). Not shipping this."
        )
        raise SystemExit(msg)
    got = _answers_on(graph, "DmlExecutionProvider", ids, mask) if fp16 else faithful
    print(f"parity: largest drift where it runs {float(np.abs(wanted - got).max()):.2e}")
    _check_flips(wanted, got, allowed)
    return got


def _check_flips(
    wanted: npt.NDArray[np.float32], got: npt.NDArray[np.float32], allowed: float
) -> None:
    claims = len(wanted)
    changed = wanted.argmax(axis=1) != got.argmax(axis=1)
    ordered = np.sort(wanted, axis=1)
    margin = ordered[:, -1] - ordered[:, -2]
    decided = int((changed & (margin > allowed)).sum())
    ties = int((changed & (margin <= allowed)).sum())

    print(f"parity: over {claims:,} claims, {decided:,} answers changed, {ties:,} ties reordered")
    if decided:
        msg = (
            f"the exported graph answers differently from the model it came from: {decided:,} "
            f"answers changed on a margin wider than {allowed:.2e}. Not shipping this."
        )
        raise SystemExit(msg)
    if ties > claims // BULK_FRACTION:
        msg = (
            f"{ties:,} of {claims:,} claims came back with a different subject. Every one is "
            f"within the drift, but a graph this unsteady is not the model. Not shipping this."
        )
        raise SystemExit(msg)


def _validated_threshold(record: Record, subjects: Sequence[str]) -> float:
    threshold = record["validation"].get("threshold", 0.5)
    floor = COIN_FACTOR / len(subjects)
    if threshold < floor:
        msg = (
            f"threshold {threshold:.3f} is below {floor:.3f}, which for {len(subjects):,} "
            f"subjects is what a coin lands on. This model does not abstain. Not shipping it."
        )
        raise SystemExit(msg)
    return threshold


@dataclass(frozen=True)
class Abstention:
    threshold: float
    lines: list[float | None] | None
    by_language: dict[str, float | None] | None
    carried: Record | None
    aspects_at: list[float | None] | None


def _held_out_at_one_line(record: Record) -> Record | None:
    at_one_line = record.get("test", {}).get("at_validation_threshold", {})
    if at_one_line.get("coverage") is None:
        return None
    return {
        "games": len(record.get("games", {}).get("test", [])),
        "claims": record.get("claims", {}).get("test"),
        "coverage": at_one_line.get("coverage"),
        "accuracy": at_one_line.get("accuracy"),
        "macro_f1": record.get("test", {}).get("macro_f1"),
        "measured_on": "held-out games",
    }


def _aspect_thresholds(args: argparse.Namespace, subjects: list[str]) -> list[float | None]:
    drawn = aspect_lines(args.lines_from, subjects, args.min_accuracy) if args.lines_from else None
    aspects_at: list[float | None] = [0.5] * len(subjects) if drawn is None else drawn
    nameable = sum(line is not None for line in aspects_at)
    print(f"aspects    {nameable:,} of {len(subjects):,} subjects can be named beside another")
    return aspects_at


def _draw_abstention(
    args: argparse.Namespace, record: Record, subjects: list[str], threshold: float
) -> Abstention:
    lines: list[float | None] | None
    by_language: dict[str, float | None] | None
    carried: Record | None
    lines, by_language, carried = (
        abstention_lines(
            args.lines_from,
            args.data,
            subjects,
            args.min_accuracy,
            args.min_language_claims,
        )
        if args.lines_from
        else (None, None, None)
    )
    if carried is None:
        carried = _held_out_at_one_line(record)
    aspects_at = _aspect_thresholds(args, subjects) if record.get("aspects") else None
    return Abstention(threshold, lines, by_language, carried, aspects_at)


def _report_lines(subjects: list[str], rule: Abstention) -> None:
    lines = rule.lines
    by_language = rule.by_language
    if lines is None or by_language is None:
        return
    silent = [name for name, line in zip(subjects, lines, strict=True) if line is None]
    drawn = sum(1 for line in lines if line is not None)
    print(f"lines      {drawn:,} of {len(subjects):,} subjects have one")
    if silent:
        print(f"           silent: {', '.join(silent)}")
    quiet = sorted(name for name, line in by_language.items() if line is None)
    spoke = sum(1 for line in by_language.values() if line is not None)
    print(f"languages  {spoke:,} of {len(by_language):,} have one")
    if quiet:
        print(f"           silent: {', '.join(quiet)}")


def _write_reader(
    run: Path, record: Record, categories: str, graph: Path, rule: Abstention
) -> None:
    subjects = record["subjects"]
    usual_declined = 1.0 - rule.carried["coverage"] if rule.carried else None
    (run / "reader.json").write_text(
        json.dumps(
            {
                "categories": categories,
                "subjects": subjects,
                "threshold": rule.threshold,
                "thresholds": rule.lines,
                "language_thresholds": rule.by_language,
                "max_tokens": record["max_length"],
                "max_batch": most_claims_at_once(graph),
                "context": record.get("context", False),
                "mark": record.get("mark", False),
                "prefix": record.get("prefix", False),
                "headset_marker": record.get("headset_marker", False),
                **({"aspect_thresholds": rule.aspects_at} if record.get("aspects") else {}),
                "trained_from": record["backbone"],
                "data_fingerprint": record["data_fingerprint"],
                "lines_fingerprint": rule_fingerprint(
                    rule.threshold, subjects, rule.lines, rule.by_language
                ),
                "name": READER_NAME,
                "run_id": run.name,
                "usual_declined": usual_declined,
                "held_out": rule.carried,
            },
            indent=2,
        ),
        encoding="utf-8",
    )


def main() -> None:
    args = _parse_args()
    run = _run_directory(args.run)
    record = json.loads((run / "run.json").read_text(encoding="utf-8"))
    subjects = record["subjects"]

    tokenizer = backbones.load(AutoTokenizer, run / "tokenizer")
    _texts, input_ids, attention_mask = _encode_claims(args, record, tokenizer)
    encoded = (input_ids, attention_mask)

    graph = run / "model.onnx"
    options = GraphOptions(fp16=args.fp16, external_data=args.external_data, opset=args.opset)
    wanted = _build_apart(run, record, encoded, options)
    got = _check_parity(graph, wanted, encoded, fp16=args.fp16)

    threshold = _validated_threshold(record, subjects)
    rule = _draw_abstention(args, record, subjects, threshold)
    _report_lines(subjects, rule)
    if rule.lines is not None and rule.by_language is not None:
        crossed_the_line(wanted, got, rule.lines, HALF_LINE_ROOM if args.fp16 else TOLERANCE)
    _write_reader(run, record, args.categories, graph, rule)

    # A tokenizer saved from a padded run carries that padding to whatever loads it.
    shipped = json.loads((run / "tokenizer" / "tokenizer.json").read_text(encoding="utf-8"))
    shipped["padding"] = None
    shipped["truncation"] = None
    (run / "tokenizer.json").write_text(json.dumps(shipped, ensure_ascii=False), encoding="utf-8")

    card = run / "MODEL_CARD.md"
    card.write_text(model_card(run), encoding="utf-8")
    print(f"wrote {graph} and {card}")


if __name__ == "__main__":
    main()
