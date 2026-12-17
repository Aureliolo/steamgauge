"""Fine-tunes a multilingual encoder to read one claim.

Two heads on a shared trunk: which subject the claim is about, and whether it is praise, a
complaint, or neither. One forward pass produces both, plus the pooled vector the clustering
uses, which is the reason for fine-tuning the encoder rather than bolting a classifier onto a
frozen one.

The loss is weighted by the labeller's own confidence. A claim they called "low" moves the
model less than one they called "high", because throwing that away and training on a flattened
id discards the only thing the annotator said about their own uncertainty.

    python train.py --backbone xlm-roberta-base
    python train.py --backbone Alibaba-NLP/gte-multilingual-base --epochs 4
"""

from __future__ import annotations

import argparse
import itertools
import json
import math
import operator
import re
import shutil
import subprocess
import time
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any, NotRequired, Protocol, TypedDict, cast, final, override

import numpy as np
import numpy.typing as npt
import torch
from torch.utils.data import DataLoader, Dataset
from transformers import AutoModel, AutoTokenizer, get_linear_schedule_with_warmup  # pyright: ignore[reportUnknownVariableType]  # transformers leaves the scheduler's parameters unannotated

import backbones
import claimdata
from typed_calls import manual_seed, save_pretrained

if TYPE_CHECKING:
    from collections.abc import Callable, Iterable, Iterator, Mapping, Sequence

    from transformers import PreTrainedTokenizerBase

type Item = dict[str, torch.Tensor]
type FloatArray = npt.NDArray[np.floating[Any]]
type IntArray = npt.NDArray[np.integer[Any]]

HERE = Path(__file__).resolve().parent
POLARITIES = claimdata.POLARITIES

NEUTRAL = 2

SHORT_CLAIM = 40
MEDIUM_CLAIM = 140

PROGRESS_EVERY = 50

SPECIAL_TOKENS_ON_A_PAIR = 4

GIGABYTE = 2**30

DEFAULT_TRUNK_WIDTH = 768

WARMUP_ITERATIONS = 3

WEIGHT_DECAY = 0.01
WARMUP_SHARE = 0.1

ASPECT_LOGITS_AT = 3

EPSILON = 1e-8

ASPECT_ANSWERS = 1 + len(POLARITIES)

MARK = "**"

HEADSET = "Played in a VR headset."

_SMALL_CAPITAL_LETTERS: dict[str, str] = json.loads(
    (HERE.parent / "crates" / "steamgauge-core" / "src" / "small-capitals.json").read_text(
        encoding="utf-8"
    )
)
SMALL_CAPITALS = str.maketrans(_SMALL_CAPITAL_LETTERS)


def plain(text: str) -> str:
    return text.translate(SMALL_CAPITALS)


class TextTokenizer(Protocol):
    def __call__(
        self,
        text: str,
        pair: str | None = None,
        /,
        **kwargs: Any,  # ruff: ignore[any-type] mirrors transformers' open keyword set
    ) -> Mapping[str, Any]: ...


class Encoding(Protocol):
    @property
    def offsets(self) -> list[tuple[int, int]]: ...

    @property
    def ids(self) -> list[int]: ...


class Encoder(Protocol):
    def encode(
        self, sequence: str, pair: str | None = None, *, add_special_tokens: bool = True
    ) -> Encoding: ...


class Scorer(Protocol):
    def eval(self) -> object: ...

    def __call__(
        self, input_ids: torch.Tensor, attention_mask: torch.Tensor, /
    ) -> tuple[torch.Tensor, ...]: ...


class ShippedTokenizer:
    def __init__(self, tokenizer: Encoder) -> None:
        self.tokenizer = tokenizer

    def __call__(self, text: str, pair: str | None = None, /, **_options: object) -> dict[str, Any]:
        encoded = self.tokenizer.encode(text, pair, add_special_tokens=False)
        return {"offset_mapping": encoded.offsets, "input_ids": encoded.ids}


@dataclass(frozen=True, kw_only=True)
class Reading:
    max_length: int
    context: bool = False
    mark: bool = False
    prefix: bool = False
    headset_marker: bool = False

    @classmethod
    def recorded(cls, record: Mapping[str, Any], max_length: int) -> Reading:
        return cls(
            max_length=max_length,
            context=bool(record.get("context", False)),
            mark=bool(record.get("mark", False)),
            prefix=bool(record.get("prefix", False)),
            headset_marker=bool(record.get("headset_marker", False)),
        )


@dataclass(frozen=True, kw_only=True)
class Weighting:
    ambiguous_weight: float = 1.0
    split_wrong_weight: float = 1.0
    balance: float = 0.0
    language_balance: float = 0.0
    second_weight: float = 0.0


UNWEIGHTED = Weighting()


def rarity(keys: Iterable[str], exponent: float) -> dict[str, float]:
    counts: dict[str, int] = {}
    for key in keys:
        counts[key] = counts.get(key, 0) + 1
    commonest = max(counts.values()) if counts else 1
    return {key: (commonest / count) ** exponent for key, count in counts.items()}


class Claims(Dataset[Item]):
    def __init__(
        self,
        claims: Sequence[claimdata.Claim],
        tokenizer: TextTokenizer,
        subjects: Sequence[str],
        reading: Reading,
        weighting: Weighting = UNWEIGHTED,
    ) -> None:
        self.claims = claims
        self.reading = reading
        self.weighting = weighting
        self.balance: dict[str, float] = (
            rarity((claim.subject for claim in claims), weighting.balance)
            if weighting.balance
            else {}
        )
        self.language_balance: dict[str, float] = (
            rarity((claim.language for claim in claims), weighting.language_balance)
            if weighting.language_balance
            else {}
        )
        self.tokenizer = tokenizer
        self.subjects = {name: index for index, name in enumerate(subjects)}
        self.polarities = {name: index for index, name in enumerate(POLARITIES)}
        self.windows = [self.window(claim) for claim in claims] if reading.context else []

    def __len__(self) -> int:
        return len(self.claims)

    def window(self, claim: claimdata.Claim) -> str:
        cut = self.cut(claim)
        if self.reading.headset_marker and claim.headset_only:
            return f"{HEADSET} {cut}"
        return cut

    def cut(self, claim: claimdata.Claim) -> str:
        at = claim.review_offset
        if at < 0:
            return claim.review
        offsets: list[tuple[int, int]] = self.tokenizer(
            claim.review, add_special_tokens=False, return_offsets_mapping=True
        )["offset_mapping"]
        if not offsets:
            return claim.review
        ends = at + len(claim.text)
        first = next((index for index, (_, end) in enumerate(offsets) if end > at), 0)
        last = next(
            (index for index, (start, _) in enumerate(offsets) if start >= ends), len(offsets)
        )
        spare = max(self.reading.max_length - 2 * (last - first) - SPECIAL_TOKENS_ON_A_PAIR, 0) // 2
        opens = offsets[max(first - spare, 0)][0]
        closes = offsets[min(max(last + spare, 1), len(offsets)) - 1][1]
        if not self.reading.mark:
            return claim.review[opens:closes]
        return (
            f"{claim.review[opens:at]}{MARK} {claim.review[at:ends]} {MARK}"
            f"{claim.review[ends:closes]}"
        )

    def pair(self, at: int) -> tuple[str, ...]:
        claim = self.claims[at]
        text = plain(claim.text)
        asked = f"query: {text}" if self.reading.prefix else text
        if not self.reading.context:
            return (asked,)
        window = plain(self.windows[at])
        return asked, f"passage: {window}" if self.reading.prefix else window

    @override
    def __getitem__(self, index: int) -> Item:
        claim = self.claims[index]
        encoded = self.tokenizer(
            *self.pair(index),
            truncation=True,
            max_length=self.reading.max_length,
            padding="max_length",
            return_tensors="pt",
        )
        return {
            "input_ids": encoded["input_ids"][0],
            "attention_mask": encoded["attention_mask"][0],
            "subject": torch.tensor(self.subjects[claim.subject]),
            "polarity": torch.tensor(self.polarities.get(claim.polarity, NEUTRAL)),
            "subject_target": self.target(
                self.subjects, claim.subject, claim.second_subject, len(self.subjects)
            ),
            "polarity_target": self.target(
                self.polarities, claim.polarity, claim.second_polarity, len(POLARITIES)
            ),
            "weight": torch.tensor(self.weight_of(claim), dtype=torch.float),
            **dict(zip(("aspect", "aspect_known"), self.aspect_target(claim), strict=True)),
        }

    def aspect_target(self, claim: claimdata.Claim) -> tuple[torch.Tensor, torch.Tensor]:
        size = len(self.subjects)
        answer = torch.zeros(size, dtype=torch.long)
        covers = claim.covers()
        known = torch.full((size,), fill_value=covers is not None, dtype=torch.bool)
        for subject, polarity in (covers or {claim.subject: claim.polarity}).items():
            if subject in self.subjects:
                answer[self.subjects[subject]] = 1 + self.polarities.get(polarity, NEUTRAL)
                known[self.subjects[subject]] = True
        return answer, known

    def target(
        self, index: Mapping[str, int], first: str, second: str | None, size: int
    ) -> torch.Tensor:
        distribution = torch.zeros(size, dtype=torch.float)
        at = index.get(first, size - 1)
        second_weight = self.weighting.second_weight
        if second is None or second_weight <= 0 or second not in index:
            distribution[at] = 1.0
            return distribution
        distribution[at] = 1.0 - second_weight
        distribution[index[second]] += second_weight
        return distribution

    def weight_of(self, claim: claimdata.Claim) -> float:
        weight = claim.weight
        if claim.ambiguous:
            weight *= self.weighting.ambiguous_weight
        if claim.split_wrong:
            weight *= self.weighting.split_wrong_weight
        return (
            weight
            * self.balance.get(claim.subject, 1.0)
            * self.language_balance.get(claim.language, 1.0)
        )


class Pool(Claims):
    def __init__(
        self,
        claims: Sequence[claimdata.Claim],
        tokenizer: TextTokenizer,
        subjects: Sequence[str],
        reading: Reading,
        targets: tuple[FloatArray, FloatArray] | None = None,
    ) -> None:
        super().__init__(claims, tokenizer, subjects, reading)
        self.targets = targets

    @override
    def __getitem__(self, index: int) -> Item:
        encoded = self.tokenizer(
            *self.pair(index),
            truncation=True,
            max_length=self.reading.max_length,
            padding="max_length",
            return_tensors="pt",
        )
        item = {
            "input_ids": encoded["input_ids"][0],
            "attention_mask": encoded["attention_mask"][0],
        }
        if self.targets is not None:
            subject, polarity = self.targets
            item["subject"] = torch.as_tensor(subject[index].astype(np.float32))
            item["polarity"] = torch.as_tensor(polarity[index].astype(np.float32))
        return item


def load_targets(
    path: str | Path, pool: Sequence[claimdata.Claim], subjects: Sequence[str]
) -> tuple[FloatArray, FloatArray]:
    targets = np.load(path, allow_pickle=False)
    if list(targets["subjects"]) != list(subjects):
        msg = f"{path} answers over {list(targets['subjects'])}, not {subjects}"
        raise SystemExit(msg)
    keys = list(
        zip(
            targets["app_id"].tolist(),
            targets["review_id"].tolist(),
            targets["claim_index"].tolist(),
            strict=False,
        )
    )
    wanted = [(claim.app_id, claim.review_id, claim.claim_index) for claim in pool]
    if keys != wanted:
        msg = f"{path} answers a different pool from the one loaded; read it again"
        raise SystemExit(msg)
    return targets["subject"], targets["polarity"]


def symmetric_kl(left: torch.Tensor, right: torch.Tensor) -> torch.Tensor:
    left = torch.log_softmax(left.float(), dim=-1)
    right = torch.log_softmax(right.float(), dim=-1)
    forward = torch.nn.functional.kl_div(left, right, log_target=True, reduction="none").sum(-1)
    backward = torch.nn.functional.kl_div(right, left, log_target=True, reduction="none").sum(-1)
    return (forward + backward) / 2


def forever(loader: Iterable[Item]) -> Iterator[Item]:
    while True:
        yield from loader


def recompute_activations(model: ClaimReader) -> None:
    model.trunk.gradient_checkpointing_enable(
        gradient_checkpointing_kwargs={"use_reentrant": False}
    )


def average_of(
    model: torch.nn.Module, decay: float, *, on_host: bool
) -> torch.optim.swa_utils.AveragedModel:
    averaged = torch.optim.swa_utils.AveragedModel(
        model,
        device=torch.device("cpu") if on_host else None,
        multi_avg_fn=torch.optim.swa_utils.get_ema_multi_avg_fn(decay),  # pyright: ignore[reportUnknownArgumentType]  # torch leaves the callback's third parameter unannotated
    )
    if on_host and torch.cuda.is_available():
        # The allocator keeps what it freed reserved, so it goes back to the card's other users.
        torch.cuda.empty_cache()
    return averaged


class BestEpoch:
    def __init__(self) -> None:
        self.score: float | None = None
        self.epoch: int | None = None
        self.weights: dict[str, torch.Tensor] = {}

    def offer(self, score: float, epoch: int, model: torch.nn.Module) -> bool:
        if self.score is not None and score <= self.score:
            return False
        self.score, self.epoch = score, epoch
        self.weights = {
            name: weight.detach().to("cpu", copy=True)
            for name, weight in model.named_parameters()
            if weight.requires_grad
        }
        return True

    @torch.no_grad()
    def restore(self, model: torch.nn.Module) -> None:
        # In place, so a run that recorded CUDA graphs over these tensors still reads them.
        for name, weight in model.named_parameters():
            if name in self.weights:
                weight.copy_(self.weights[name].to(weight.device))


def hold_card_memory(gigabytes: float | None, device: str) -> None:
    if device != "cuda" or gigabytes is None:
        return
    total = int(torch.cuda.get_device_properties(0).total_memory)  # pyright: ignore[reportUnknownMemberType, reportUnknownArgumentType]  # torch's device-properties class is unresolved in its stubs
    torch.cuda.set_per_process_memory_fraction(min(1.0, gigabytes * GIGABYTE / total))  # pyright: ignore[reportUnknownMemberType]  # torch leaves the fraction unannotated


def rest_after(busy: float, share: float) -> float:
    return busy * (1 - share) / share


class Paced:
    def __init__(self, loader: DataLoader[Item], share: float, device: str) -> None:
        self.loader = loader
        self.share = share
        self.device = device

    @property
    def dataset(self) -> Dataset[Item]:
        return self.loader.dataset

    def __len__(self) -> int:
        return len(self.loader)

    def __iter__(self) -> Iterator[Item]:
        if self.share >= 1:
            yield from self.loader
            return
        for batch in self.loader:
            started = time.perf_counter()
            yield batch
            if self.device == "cuda":
                torch.cuda.synchronize()
            time.sleep(rest_after(time.perf_counter() - started, self.share))


def charged(
    logits: torch.Tensor, target: torch.Tensor, class_weight: torch.Tensor | None = None
) -> torch.Tensor:
    log_probabilities = torch.log_softmax(logits.float(), dim=-1)
    if class_weight is not None:
        target = target * class_weight
    return -(target * log_probabilities).sum(dim=-1)


def error_regularisation(
    logits: torch.Tensor, truth: torch.Tensor, margin: float = 0.0
) -> torch.Tensor:
    probabilities = torch.softmax(logits.float(), dim=-1)
    confidence = probabilities.max(dim=-1).values
    right = probabilities.argmax(dim=-1) == truth
    if not right.any() or right.all():
        return logits.sum() * 0.0
    wrong_confidence = confidence[~right]
    right_confidence = confidence[right]
    return torch.clamp(
        margin + wrong_confidence.unsqueeze(1) - right_confidence.unsqueeze(0), min=0.0
    ).mean()


def soft_cross_entropy(
    logits: torch.Tensor, target: torch.Tensor, temperature: float
) -> torch.Tensor:
    if temperature != 1.0:
        target = torch.softmax(torch.log(target.clamp(min=EPSILON)) / temperature, dim=-1)
    student = torch.log_softmax(logits.float() / temperature, dim=-1)
    return -(target * student).sum(dim=-1) * temperature**2


def aspect_loss(logits: torch.Tensor, answer: torch.Tensor, known: torch.Tensor) -> torch.Tensor:
    per_subject = torch.nn.functional.cross_entropy(
        logits.float().reshape(-1, logits.shape[-1]), answer.reshape(-1), reduction="none"
    ).view(answer.shape)
    known = known.float()
    return (per_subject * known).sum(dim=-1) / known.sum(dim=-1).clamp(min=1.0)


@dataclass(frozen=True, kw_only=True)
class TrunkLoad:
    dtype: torch.dtype | None = None
    pretrained: bool = True


PRETRAINED = TrunkLoad()
HEAD_DROPOUT = 0.1


class ClaimReader(torch.nn.Module):
    def __init__(
        self,
        backbone: str,
        subjects: int,
        pooling: str = "mean",
        *,
        aspects: bool = False,
        load: TrunkLoad = PRETRAINED,
    ) -> None:
        super().__init__()
        # Typed `Any` because peft's wrapper replaces the transformers model in `adapt`.
        self.trunk: Any = (
            backbones.load(AutoModel, backbone, torch_dtype=load.dtype)
            if load.pretrained
            else backbones.shape(backbone, torch_dtype=load.dtype)
        )
        width: int = getattr(self.trunk.config, "hidden_size", DEFAULT_TRUNK_WIDTH)
        self.pooling = pooling
        # Handed a [batch, key] mask, transformers asks the card whether it is all ones, which
        # a CUDA graph cannot answer, so the square mask is built directly.
        self.square_mask = False
        self.drop = torch.nn.Dropout(HEAD_DROPOUT)
        self.subject = torch.nn.Linear(width, subjects)
        self.polarity = torch.nn.Linear(width, len(POLARITIES))
        self.aspects = torch.nn.Linear(width, subjects * ASPECT_ANSWERS) if aspects else None

    @override
    def forward(
        self, input_ids: torch.Tensor, attention_mask: torch.Tensor
    ) -> tuple[torch.Tensor, ...]:
        trunk_mask = (
            attention_mask[:, None, :].expand(-1, attention_mask.shape[1], -1)
            if self.square_mask
            else attention_mask
        )
        hidden = self.trunk(input_ids=input_ids, attention_mask=trunk_mask).last_hidden_state
        if self.pooling == "last":
            last = attention_mask.sum(dim=1) - 1
            pooled = hidden[torch.arange(hidden.shape[0], device=hidden.device), last]
        else:
            mask = attention_mask.unsqueeze(-1).to(hidden.dtype)
            pooled = (hidden * mask).sum(dim=1) / mask.sum(dim=1).clamp(min=1e-9)
        # A trunk held in bf16 to fit the card feeds heads kept in fp32, and outside autocast
        # the two do not multiply.
        pooled = pooled.to(self.subject.weight.dtype)
        dropped = self.drop(pooled)
        read = self.subject(dropped), self.polarity(dropped), pooled
        if self.aspects is None:
            return read
        return (
            *read,
            self.aspects(dropped).view(-1, self.subject.out_features, ASPECT_ANSWERS),
        )


class Passes(torch.nn.Module):
    def __init__(self, model: ClaimReader, *, twice: bool, aspects: bool) -> None:
        super().__init__()
        self.model = model
        self.twice = twice
        self.aspects = aspects

    @override
    def parameters(self, recurse: bool = True) -> Iterator[torch.nn.Parameter]:
        # A graph refuses a parameter the pass never reads, and a pass without aspects reads none
        # of the aspect head.
        head = self.model.aspects
        unread: set[int] = (
            set() if self.aspects or head is None else {id(p) for p in head.parameters()}
        )
        return (p for p in super().parameters(recurse) if id(p) not in unread)

    @override
    def forward(
        self, input_ids: torch.Tensor, attention_mask: torch.Tensor
    ) -> tuple[torch.Tensor, ...]:
        subject, polarity, _, *aspects = self.model(input_ids, attention_mask)
        out = (subject, polarity, *(aspects if self.aspects else ()))
        if self.twice:
            again_subject, again_polarity, *_ = self.model(input_ids, attention_mask)
            out = (*out, again_subject, again_polarity)
        return out


def graphed(
    model: ClaimReader,
    shapes: Mapping[str, tuple[int, int]],
    *,
    rdrop: bool,
    aspects: bool,
    device: str,
) -> dict[str, Callable[..., tuple[torch.Tensor, ...]]]:
    model.square_mask = True
    pooler = getattr(model.trunk, "pooler", None)
    if pooler is not None:
        # Never read, so never given a gradient, and a graph insists every parameter takes part.
        pooler.requires_grad_(requires_grad=False)
    names = list(shapes)
    callables = tuple(
        Passes(model, twice=rdrop, aspects=aspects)
        if name == "labelled"
        else Passes(model, twice=False, aspects=False)
        for name in names
    )
    samples = tuple(
        (
            torch.zeros(shapes[name], dtype=torch.long, device=device),
            torch.ones(shapes[name], dtype=torch.long, device=device),
        )
        for name in names
    )
    with torch.amp.autocast(device, dtype=torch.bfloat16, cache_enabled=False):
        recorded = torch.cuda.make_graphed_callables(
            callables, samples, num_warmup_iters=WARMUP_ITERATIONS
        )
    return {
        name: cast("Callable[..., tuple[torch.Tensor, ...]]", graph)
        for name, graph in zip(names, recorded, strict=True)
    }


def adapt(model: ClaimReader, rank: int) -> None:
    from peft import LoraConfig, get_peft_model  # ruff: ignore[import-outside-top-level] peft is needed only for LoRA runs

    model.trunk.gradient_checkpointing_enable(
        gradient_checkpointing_kwargs={"use_reentrant": False}
    )
    model.trunk.enable_input_require_grads()
    model.trunk = get_peft_model(
        model.trunk,
        LoraConfig(r=rank, lora_alpha=2 * rank, lora_dropout=0.05, target_modules="all-linear"),
    )


def parameter_groups(
    model: ClaimReader, learning_rate: float, decay: float
) -> list[dict[str, Any]]:
    trainable = [(name, p) for name, p in model.named_parameters() if p.requires_grad]
    if decay >= 1.0:
        return [{"params": [p for _, p in trainable], "lr": learning_rate}]
    depth: int = getattr(model.trunk.config, "num_hidden_layers", 0)
    layered = re.compile(r"\.(?:layer|layers|h)\.(\d+)\.")
    groups: dict[float, list[torch.nn.Parameter]] = {}
    for name, parameter in trainable:
        if not name.startswith("trunk."):
            rate = learning_rate
        elif (found := layered.search(name)) is not None:
            rate = learning_rate * decay ** (depth - int(found.group(1)))
        elif "embed" in name:
            rate = learning_rate * decay ** (depth + 1)
        else:
            rate = learning_rate
        groups.setdefault(rate, []).append(parameter)
    return [{"params": parameters, "lr": rate} for rate, parameters in groups.items()]


class ClassScore(TypedDict):
    precision: float
    recall: float
    f1: float
    support: int


def macro_f1(
    truth: IntArray, predicted: IntArray, classes: Sequence[str]
) -> tuple[float, dict[str, ClassScore]]:
    scores: list[float] = []
    per_class: dict[str, ClassScore] = {}
    for index, name in enumerate(classes):
        hit = int(((predicted == index) & (truth == index)).sum())
        said = int((predicted == index).sum())
        was = int((truth == index).sum())
        if was == 0:
            continue
        precision = hit / said if said else 0.0
        recall = hit / was
        f1 = 2 * precision * recall / (precision + recall) if precision + recall else 0.0
        per_class[name] = {"precision": precision, "recall": recall, "f1": f1, "support": was}
        scores.append(f1)
    return (sum(scores) / len(scores) if scores else 0.0), per_class


def expected_calibration_error(
    confidence: FloatArray, correct: FloatArray, bins: int = 15
) -> float:
    edges = np.linspace(0.0, 1.0, bins + 1)
    error = 0.0
    for low, high in itertools.pairwise(edges):
        inside = (confidence > low) & (confidence <= high)
        if not inside.any():
            continue
        error += float(inside.mean() * abs(correct[inside].mean() - confidence[inside].mean()))
    return error


class CurvePoint(TypedDict):
    threshold: float
    coverage: float
    accuracy: float


class ChosenThreshold(TypedDict):
    threshold: float
    coverage: float
    accuracy: float | None
    met: bool


def risk_coverage(
    confidence: FloatArray, correct: FloatArray, min_accuracy: float
) -> tuple[list[CurvePoint], ChosenThreshold]:
    curve: list[CurvePoint] = []
    for floor in np.arange(0.05, 0.991, 0.01):
        sure = confidence >= floor
        if not sure.any():
            continue
        curve.append(
            {
                "threshold": round(float(floor), 3),
                "coverage": float(sure.mean()),
                "accuracy": float(correct[sure].mean()),
            }
        )

    meeting = [point for point in curve if point["accuracy"] >= min_accuracy]
    if meeting:
        best = max(meeting, key=operator.itemgetter("coverage"))
        return curve, {
            "threshold": best["threshold"],
            "coverage": best["coverage"],
            "accuracy": best["accuracy"],
            "met": True,
        }

    if not curve:
        return curve, {"threshold": 1.0, "coverage": 0.0, "accuracy": None, "met": False}
    best = max(curve, key=operator.itemgetter("accuracy"))
    return curve, {
        "threshold": best["threshold"],
        "coverage": best["coverage"],
        "accuracy": best["accuracy"],
        "met": False,
    }


class Selective(TypedDict):
    coverage: float
    accuracy: float | None
    answered: int


def selective(
    confidence_and_predictions: tuple[FloatArray, IntArray],
    truth: Sequence[int] | IntArray,
    threshold: float,
) -> Selective:
    confidence, predicted = confidence_and_predictions
    truth = np.asarray(truth)
    sure = confidence >= threshold
    if not sure.any():
        return {"coverage": 0.0, "accuracy": None, "answered": 0}
    correct = (predicted[sure] == truth[sure]).astype(float)
    return {
        "coverage": float(sure.mean()),
        "accuracy": float(correct.mean()),
        "answered": int(sure.sum()),
    }


@torch.no_grad()
def logits_of(model: Scorer, loader: Iterable[Item], device: str) -> FloatArray:
    model.eval()
    logits: list[torch.Tensor] = []
    for batch in loader:
        subject, *_ = model(batch["input_ids"].to(device), batch["attention_mask"].to(device))
        logits.append(subject.float().cpu())
    return torch.cat(logits).numpy()


@torch.no_grad()
def aspect_logits_of(model: ClaimReader, loader: Iterable[Item], device: str) -> FloatArray:
    model.eval()
    logits: list[torch.Tensor] = []
    for batch in loader:
        read = model(batch["input_ids"].to(device), batch["attention_mask"].to(device))
        logits.append(read[ASPECT_LOGITS_AT].float().cpu())
    return torch.cat(logits).numpy()


def confidence_of(
    model: Scorer, loader: Iterable[Item], device: str
) -> tuple[FloatArray, IntArray]:
    probabilities = torch.softmax(torch.as_tensor(logits_of(model, loader, device)), dim=1).numpy()
    return probabilities.max(axis=1), probabilities.argmax(axis=1)


def area_under_risk_coverage(confidence: FloatArray, correct: FloatArray) -> float:
    if not len(confidence):
        return 0.0
    order = np.argsort(-confidence)
    ranked = correct[order]
    ordered = confidence[order]
    ends = np.append(np.flatnonzero(ordered[:-1] > ordered[1:]) + 1, len(ordered))
    risks = np.array([1.0 - ranked[:size].mean() for size in ends.tolist()])
    return float(np.repeat(risks, np.diff(ends, prepend=0)).mean())


class Agreement(TypedDict):
    claims: int
    accuracy: float | None


class ReadTwice(TypedDict):
    claims: int
    against_first: float
    against_second: float
    against_either: float
    where_both_agree: Agreement


@final
class Nothing(TypedDict): ...


def scored_twice(
    predicted: IntArray,
    truth: IntArray,
    claims: Sequence[claimdata.Claim],
    index_of: Mapping[str, int],
) -> ReadTwice | Nothing:
    twice = np.array([claim.second_subject is not None for claim in claims], dtype=bool)
    if not twice.any():
        return {}
    second = np.array(
        [
            index_of.get(claim.second_subject, -1) if claim.second_subject is not None else -1
            for claim in claims
        ]
    )
    correct = (predicted == truth).astype(float)
    right_by_second = (predicted == second).astype(float)
    agreed = twice & (second == truth)
    return {
        "claims": int(twice.sum()),
        "against_first": float(correct[twice].mean()),
        "against_second": float(right_by_second[twice].mean()),
        "against_either": float(np.maximum(correct, right_by_second)[twice].mean()),
        "where_both_agree": {
            "claims": int(agreed.sum()),
            "accuracy": float(correct[agreed].mean()) if agreed.any() else None,
        },
    }


class AspectF1(TypedDict):
    covered: int
    called: int
    precision: float | None
    recall: float | None
    f1: float | None


class AspectScores(TypedDict):
    all: AspectF1
    beyond_the_first: AspectF1
    macro_f1: float | None
    polarity_where_both_say_covered: float | None
    per_subject: dict[str, AspectF1]


def aspect_scores(
    logits: torch.Tensor, claims: Sequence[claimdata.Claim], subjects: Sequence[str]
) -> AspectScores | Nothing:
    index_of = {name: index for index, name in enumerate(subjects)}
    predicted = logits.argmax(dim=-1).numpy()
    rows: list[tuple[int, bool, int, int]] = []
    for at, claim in enumerate(claims):
        covers = claim.covers()
        for subject, slot in index_of.items():
            if covers is None and subject != claim.subject:
                continue
            said = (covers or {claim.subject: claim.polarity}).get(subject)
            answer = (
                0
                if said is None
                else 1 + (POLARITIES.index(said) if said in POLARITIES else NEUTRAL)
            )
            rows.append((slot, subject == claim.subject, answer, int(predicted[at, slot])))
    if not rows:
        return {}
    index, first, truth, guess = (np.array(column) for column in zip(*rows, strict=True))
    present, called = truth > 0, guess > 0

    def f1(where: npt.NDArray[np.bool_]) -> AspectF1:
        hits = int((present & called & where).sum())
        wanted, given = int((present & where).sum()), int((called & where).sum())
        precision = hits / given if given else None
        recall = hits / wanted if wanted else None
        return {
            "covered": wanted,
            "called": given,
            "precision": precision,
            "recall": recall,
            "f1": (
                2 * precision * recall / (precision + recall)
                if precision and recall
                else 0.0
                if wanted
                else None
            ),
        }

    per_subject = {name: f1(index == at) for name, at in index_of.items()}
    scored = [row["f1"] for row in per_subject.values() if row["covered"] and row["f1"] is not None]
    both = present & called
    return {
        "all": f1(np.ones_like(present)),
        "beyond_the_first": f1(~first),
        "macro_f1": float(np.mean(scored)) if scored else None,
        "polarity_where_both_say_covered": (
            float((truth[both] == guess[both]).mean()) if both.any() else None
        ),
        "per_subject": per_subject,
    }


class Abstention(TypedDict):
    answers_for: float
    accuracy: float | None


class Accuracy(TypedDict):
    accuracy: float
    claims: int


class Metrics(TypedDict):
    accuracy: float
    macro_f1: float
    aspects: AspectScores | Nothing | None
    read_twice: ReadTwice | Nothing
    threshold: float
    threshold_coverage: float
    threshold_accuracy: float | None
    threshold_met: bool
    min_accuracy: float
    risk_coverage: list[CurvePoint]
    aurc: float
    polarity_macro_f1: float
    calibration_error: float
    on_clear_cut: float | None
    on_contested: float | None
    per_subject: dict[str, ClassScore]
    per_language: dict[str, Accuracy]
    per_length: dict[str, Accuracy]
    abstention: dict[str, Abstention]
    at_validation_threshold: NotRequired[Selective]


@dataclass(frozen=True)
class Split:
    loader: Iterable[Item]
    claims: Sequence[claimdata.Claim]


@torch.no_grad()
def evaluate(
    model: ClaimReader,
    split: Split,
    device: str,
    subjects: Sequence[str],
    min_accuracy: float = 0.75,
) -> Metrics:
    model.eval()
    claims = split.claims
    subject_parts: list[torch.Tensor] = []
    polarity_parts: list[torch.Tensor] = []
    aspect_parts: list[torch.Tensor] = []
    for batch in split.loader:
        subject, polarity, *read = model(
            batch["input_ids"].to(device), batch["attention_mask"].to(device)
        )
        subject_parts.append(subject.float().cpu())
        polarity_parts.append(polarity.float().cpu())
        if len(read) > 1:
            aspect_parts.append(read[1].float().cpu())

    subject_logits = torch.cat(subject_parts)
    polarity_logits = torch.cat(polarity_parts)
    probabilities = torch.softmax(subject_logits, dim=1).numpy()
    predicted = probabilities.argmax(axis=1)
    index_of = {name: index for index, name in enumerate(subjects)}
    truth = np.array([index_of[claim.subject] for claim in claims])

    confidence = probabilities.max(axis=1)
    correct = (predicted == truth).astype(float)
    macro, per_class = macro_f1(truth, predicted, subjects)

    polarity_index = {name: index for index, name in enumerate(POLARITIES)}
    polarity_truth = np.array([polarity_index.get(claim.polarity, NEUTRAL) for claim in claims])
    polarity_predicted = polarity_logits.argmax(dim=1).numpy()
    polarity_macro, _ = macro_f1(polarity_truth, polarity_predicted, POLARITIES)

    by_language: defaultdict[str, list[float]] = defaultdict(list)
    by_length: defaultdict[str, list[float]] = defaultdict(list)
    for claim, hit in zip(claims, correct, strict=False):
        by_language[claim.language or "unknown"].append(float(hit))
        bucket = (
            "short"
            if len(claim.text) < SHORT_CLAIM
            else "medium"
            if len(claim.text) < MEDIUM_CLAIM
            else "long"
        )
        by_length[bucket].append(float(hit))

    contested = np.array([claim.ambiguous for claim in claims])
    abstention: dict[str, Abstention] = {}
    for floor in (0.3, 0.5, 0.7, 0.9):
        sure = confidence >= floor
        abstention[str(floor)] = {
            "answers_for": float(sure.mean()),
            "accuracy": float(correct[sure].mean()) if sure.any() else None,
        }

    curve, chosen = risk_coverage(confidence, correct, min_accuracy)

    return {
        "accuracy": float(correct.mean()),
        "macro_f1": macro,
        "aspects": aspect_scores(torch.cat(aspect_parts), claims, subjects)
        if aspect_parts
        else None,
        "read_twice": scored_twice(predicted, truth, claims, index_of),
        "threshold": chosen["threshold"],
        "threshold_coverage": chosen["coverage"],
        "threshold_accuracy": chosen["accuracy"],
        "threshold_met": chosen["met"],
        "min_accuracy": min_accuracy,
        "risk_coverage": curve,
        "aurc": area_under_risk_coverage(confidence, correct),
        "polarity_macro_f1": polarity_macro,
        "calibration_error": expected_calibration_error(confidence, correct),
        "on_clear_cut": float(correct[~contested].mean()) if (~contested).any() else None,
        "on_contested": float(correct[contested].mean()) if contested.any() else None,
        "per_subject": per_class,
        "per_language": {
            name: {"accuracy": float(np.mean(hits)), "claims": len(hits)}
            for name, hits in sorted(by_language.items(), key=lambda pair: -len(pair[1]))
        },
        "per_length": {
            name: {"accuracy": float(np.mean(hits)), "claims": len(hits)}
            for name, hits in by_length.items()
        },
        "abstention": abstention,
    }


def git_sha() -> str:
    git = shutil.which("git")
    if git is None:
        return "unknown"
    try:
        return subprocess.check_output([git, "rev-parse", "HEAD"], text=True).strip()  # ruff: ignore[subprocess-without-shell-equals-true] fixed arguments to the resolved git
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


@dataclass(frozen=True)
class Labelled:
    claims: list[claimdata.Claim]
    headset_marker: bool
    newer: list[Path]
    train: list[claimdata.Claim]
    validation: list[claimdata.Claim]
    test: list[claimdata.Claim]
    subjects: list[str]


def labelled(args: argparse.Namespace) -> Labelled:
    claims = claimdata.load(args.data)
    headset_marker = claimdata.headset_told(claims)
    newer = claimdata.labels_newer_than(args.data, HERE.parent / "reference" / "claims")
    if newer:
        print(
            f"WARNING: {len(newer):,} label files are newer than {args.data}, the first being "
            f"{newer[0]}; this run learns an export that lacks them. "
            f"`steamgauge export-training` writes a current one.",
            flush=True,
        )
    if args.only_language:
        in_language = [claim for claim in claims if claim.language in args.only_language]
        print(
            f"{len(in_language):,} of {len(claims):,} claims are "
            f"{' or '.join(args.only_language)}; the rest are dropped"
        )
        claims = in_language
    train, validation, test = claimdata.split_by_game(
        claims, seed=args.split_seed, fold=args.fold, folds=args.folds
    )
    subjects = claimdata.subjects_in(claims)
    print(claimdata.summarise(claims))

    if args.train_games:
        kept_games = sorted(
            {claim.app_id for claim in train},
            key=lambda app_id: claimdata.place(app_id, args.split_seed),
        )[: args.train_games]
        train = [claim for claim in train if claim.app_id in kept_games]
        print(f"training on {len(kept_games):,} of the training games, by hash order")

    print(f"train {len(train):,}  validation {len(validation):,}  test {len(test):,} (held out)")
    return Labelled(
        claims=claims,
        headset_marker=headset_marker,
        newer=newer,
        train=train,
        validation=validation,
        test=test,
        subjects=subjects,
    )


def micro_batch(args: argparse.Namespace) -> int:
    if args.batch_size % args.accumulate:
        msg = f"--batch-size {args.batch_size} does not divide into {args.accumulate} passes"
        raise SystemExit(msg)
    micro: int = args.batch_size // args.accumulate
    if not 0 < args.card_share <= 1:
        msg = f"--card-share {args.card_share} is not a share of the card's time"
        raise SystemExit(msg)
    if args.card_memory is not None and args.card_memory <= 0:
        msg = f"--card-memory {args.card_memory} GB holds nothing"
        raise SystemExit(msg)
    return micro


def refuse_graphs(args: argparse.Namespace, device: str) -> None:
    if args.cuda_graphs and device != "cuda":
        msg = "--cuda-graphs records passes on a card, and there is none"
        raise SystemExit(msg)
    if args.cuda_graphs and (args.lora_rank or args.pooling == "last"):
        # A decoder's causal mask asks the card the same question, and no decoder is shown
        # to replay.
        msg = "--cuda-graphs is for an encoder read by mean pooling"
        raise SystemExit(msg)


def refuse_averaging(args: argparse.Namespace) -> None:
    if args.lora_rank and args.ema > 0:
        msg = "--ema keeps a copy of the whole model; it cannot run beside --lora-rank"
        raise SystemExit(msg)
    if args.keep_best and args.ema > 0:
        msg = "--keep-best chooses among epochs; --ema replaces them all with their average"
        raise SystemExit(msg)


def prepared_reader(
    args: argparse.Namespace,
    subjects: Sequence[str],
    tokenizer: PreTrainedTokenizerBase,
    device: str,
) -> ClaimReader:
    model = ClaimReader(
        args.backbone,
        len(subjects),
        pooling=args.pooling,
        aspects=args.aspects,
        load=TrunkLoad(dtype=torch.bfloat16 if args.lora_rank else None),
    )
    if args.lora_rank:
        adapt(model, args.lora_rank)
    elif args.recompute_activations:
        recompute_activations(model)
    model = model.to(device)
    if args.pooling == "last" and tokenizer.pad_token_id is None:  # pyright: ignore[reportUnknownMemberType]  # transformers types the id as a union with an unresolved member
        tokenizer.pad_token = tokenizer.eos_token  # pyright: ignore[reportUnknownMemberType]  # same union
    tokenizer.padding_side = "right"
    return model


def reading_of(args: argparse.Namespace, *, headset_marker: bool) -> Reading:
    return Reading(
        max_length=args.max_length,
        context=args.context,
        mark=args.mark,
        prefix=args.prefix,
        headset_marker=headset_marker,
    )


def split_loaders(
    args: argparse.Namespace,
    data: Labelled,
    tokenizer: PreTrainedTokenizerBase,
    micro: int,
    device: str,
) -> tuple[dict[str, Claims], dict[str, Paced]]:
    reading = reading_of(args, headset_marker=data.headset_marker)
    reweighted = Weighting(
        ambiguous_weight=args.ambiguous_weight,
        split_wrong_weight=args.split_wrong_weight,
        balance=args.balance,
        language_balance=args.language_balance,
        second_weight=args.second_weight,
    )
    datasets = {
        name: Claims(
            part,
            tokenizer,
            data.subjects,
            reading,
            reweighted if name == "train" else UNWEIGHTED,
        )
        for name, part in (
            ("train", data.train),
            ("validation", data.validation),
            ("test", data.test),
        )
    }
    loaders = {
        name: Paced(
            DataLoader(
                dataset,
                batch_size=micro if name == "train" else args.batch_size,
                shuffle=name == "train",
                # A recorded pass takes only the shape it was recorded at, and the last batch of an
                # epoch is short.
                drop_last=name == "train" and args.cuda_graphs,
                num_workers=0,
            ),
            args.card_share,
            device,
        )
        for name, dataset in datasets.items()
    }
    return datasets, loaders


def pool_loader[T](
    pool: Dataset[T], batch_size: int, seed: int, *, drop_last: bool
) -> DataLoader[T]:
    return DataLoader(
        pool,
        batch_size=batch_size,
        shuffle=True,
        drop_last=drop_last,
        num_workers=0,
        generator=torch.Generator().manual_seed(seed + 1),
    )


def taught_batches_of(
    args: argparse.Namespace, data: Labelled, tokenizer: PreTrainedTokenizerBase, micro: int
) -> tuple[Iterator[Item] | None, int]:
    if not args.pool:
        return None, 0
    if not args.pool_targets:
        msg = "--pool needs --pool-targets: a teacher's answers on it, from teach.py"
        raise SystemExit(msg)
    unlabelled = claimdata.load_pool(args.pool)
    if data.headset_marker and claimdata.headset_told(unlabelled) is not True:
        msg = (
            f"{args.pool} does not say which games are played in a headset and the labels "
            f"do; `steamgauge export-pool` again after `steamgauge store-facts`"
        )
        raise SystemExit(msg)
    targets = load_targets(args.pool_targets, unlabelled, data.subjects)
    learned = {claim.app_id for claim in data.train}
    safe = np.array([claim.app_id in learned for claim in unlabelled])
    pool_kept = [claim for claim, ok in zip(unlabelled, safe, strict=True) if ok]
    if not pool_kept:
        msg = f"{args.pool} holds no claim from a game this run trains on"
        raise SystemExit(msg)
    print(
        f"pool {len(pool_kept):,} of {len(unlabelled):,} unlabelled claims, "
        "from games this run trains on"
    )
    pool = Pool(
        pool_kept,
        tokenizer,
        data.subjects,
        reading_of(args, headset_marker=data.headset_marker),
        (targets[0][safe], targets[1][safe]),
    )
    taught = pool_loader(pool, args.pool_batch_size or micro, args.seed, drop_last=args.cuda_graphs)
    return forever(taught), len(pool_kept)


@dataclass(frozen=True)
class Setup:
    args: argparse.Namespace
    data: Labelled
    tokenizer: PreTrainedTokenizerBase
    model: ClaimReader
    device: str
    datasets: dict[str, Claims]
    loaders: dict[str, Paced]
    taught_batches: Iterator[Item] | None
    pool_claims: int


@dataclass(frozen=True)
class Optimisation:
    optimiser: torch.optim.Optimizer
    schedule: torch.optim.lr_scheduler.LRScheduler
    scaler: torch.amp.GradScaler
    averaged: torch.optim.swa_utils.AveragedModel | None


def optimisation_for(setup: Setup, steps: int) -> Optimisation:
    args = setup.args
    # Fused: on Windows card memory counts against commit, so per-parameter temporaries starve
    # the machine.
    optimiser = torch.optim.AdamW(
        parameter_groups(setup.model, args.learning_rate, args.llrd),
        weight_decay=WEIGHT_DECAY,
        fused=setup.device == "cuda",
    )
    schedule = get_linear_schedule_with_warmup(optimiser, int(steps * WARMUP_SHARE), steps)
    scaler = torch.amp.GradScaler(setup.device, enabled=setup.device == "cuda")
    averaged = (
        average_of(setup.model, args.ema, on_host=args.average_on_host) if args.ema > 0 else None
    )
    return Optimisation(optimiser, schedule, scaler, averaged)


def class_weights(data: Labelled, device: str) -> torch.Tensor:
    counts = claimdata.distribution(data.train)
    return torch.tensor(
        [
            len(data.train) / (len(data.subjects) * max(1, counts.get(name, 0)))
            for name in data.subjects
        ],
        dtype=torch.float,
        device=device,
    )


def training_passes(setup: Setup, micro: int) -> dict[str, Callable[..., tuple[torch.Tensor, ...]]]:
    args, model = setup.args, setup.model
    model.train()
    passes: dict[str, Callable[..., tuple[torch.Tensor, ...]]] = {
        "labelled": Passes(model, twice=args.rdrop > 0, aspects=args.aspects)
    }
    if setup.taught_batches is not None:
        passes["taught"] = Passes(model, twice=False, aspects=False)
    if args.cuda_graphs:
        passes = graphed(
            model,
            {
                "labelled": (micro, args.max_length),
                **(
                    {"taught": (args.pool_batch_size or micro, args.max_length)}
                    if setup.taught_batches is not None
                    else {}
                ),
            },
            rdrop=args.rdrop > 0,
            aspects=args.aspects,
            device=setup.device,
        )
        # A replay hands back gradients in the graph's own buffers and the next replay overwrites
        # them, so gradients are held from the start and zeroed in place.
        for parameter in model.parameters():
            if parameter.requires_grad:
                parameter.grad = torch.zeros_like(parameter)
    return passes


@dataclass(frozen=True)
class Training:
    setup: Setup
    optimisation: Optimisation
    passes: dict[str, Callable[..., tuple[torch.Tensor, ...]]]
    class_weights: torch.Tensor
    autocast_options: dict[str, Any]
    per_epoch: int


def labelled_loss(training: Training, batch: Item) -> torch.Tensor:
    args, device = training.setup.args, training.setup.device
    weights = training.class_weights
    input_ids = batch["input_ids"].to(device)
    attention = batch["attention_mask"].to(device)
    subject, polarity, *read = training.passes["labelled"](input_ids, attention)
    aspects = read.pop(0) if args.aspects else None
    trust = batch["weight"].to(device)
    subject_target = batch["subject_target"].to(device)
    polarity_target = batch["polarity_target"].to(device)
    subject_loss = charged(subject, subject_target, weights)
    polarity_loss = charged(polarity, polarity_target)
    loss: torch.Tensor = ((subject_loss + args.polarity_weight * polarity_loss) * trust).mean()
    if aspects is not None:
        loss = (
            loss
            + args.aspect_weight
            * (
                aspect_loss(
                    aspects,
                    batch["aspect"].to(device),
                    batch["aspect_known"].to(device),
                )
                * trust
            ).mean()
        )
    if args.error_reg > 0:
        loss = loss + args.error_reg * error_regularisation(
            subject, batch["subject"].to(device), args.error_reg_margin
        )
    if args.rdrop > 0:
        again_subject, again_polarity = read
        disagreement = symmetric_kl(subject, again_subject) + (
            args.polarity_weight * symmetric_kl(polarity, again_polarity)
        )
        again_loss = (
            (
                charged(again_subject, subject_target, weights)
                + args.polarity_weight * charged(again_polarity, polarity_target)
            )
            * trust
        ).mean()
        loss = (loss + again_loss) / 2 + args.rdrop * disagreement.mean()
    return loss


def taught_backward(training: Training, batches: Iterator[Item]) -> None:
    args, device = training.setup.args, training.setup.device
    pooled = next(batches)
    with torch.amp.autocast(device, **training.autocast_options):
        subject, polarity = training.passes["taught"](
            pooled["input_ids"].to(device), pooled["attention_mask"].to(device)
        )
        disagreement = soft_cross_entropy(
            subject, pooled["subject"].to(device), args.pool_temperature
        ) + args.polarity_weight * soft_cross_entropy(
            polarity, pooled["polarity"].to(device), args.pool_temperature
        )
    taught_loss: torch.Tensor = disagreement.mean() * args.pool_weight
    training.optimisation.scaler.scale(taught_loss).backward()  # pyright: ignore[reportUnknownMemberType]  # torch leaves Tensor.backward's parameters partly unresolved


def optimiser_step(training: Training) -> None:
    optimisation, model = training.optimisation, training.setup.model
    optimisation.scaler.unscale_(optimisation.optimiser)
    torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
    optimisation.scaler.step(optimisation.optimiser)
    optimisation.scaler.update()
    optimisation.schedule.step()
    optimisation.optimiser.zero_grad(set_to_none=not training.setup.args.cuda_graphs)
    if optimisation.averaged is not None:
        optimisation.averaged.update_parameters(model)


def train_epoch(training: Training, epoch: int) -> None:
    setup, optimisation = training.setup, training.optimisation
    args, device = setup.args, setup.device
    loader = setup.loaders["train"]
    setup.model.train()
    running = torch.zeros((), device=device)
    taken = 0
    optimisation.optimiser.zero_grad(set_to_none=not args.cuda_graphs)
    for step, batch in enumerate(loader):
        with torch.amp.autocast(device, **training.autocast_options):
            loss = labelled_loss(training, batch)
        per_pass: torch.Tensor = loss / args.accumulate
        optimisation.scaler.scale(per_pass).backward()  # pyright: ignore[reportUnknownMemberType]  # torch leaves Tensor.backward's parameters partly unresolved
        running += loss.detach()

        if (step + 1) % args.accumulate and step + 1 < len(loader):
            continue
        if setup.taught_batches is not None:
            taught_backward(training, setup.taught_batches)
        optimiser_step(training)
        taken += 1
        if taken % PROGRESS_EVERY == 1:
            reserved_note = (
                f" card {torch.cuda.memory_reserved() / GIGABYTE:.1f} GB"
                if device == "cuda"
                else ""
            )
            print(
                f"  epoch {epoch + 1:,} step {taken:,}/{training.per_epoch:,} "
                f"loss {running.item() / (step + 1):.4f}{reserved_note}",
                flush=True,
            )


def report_epoch(metrics: Metrics, epoch: int, min_accuracy: float) -> None:
    print(
        f"epoch {epoch + 1:,}: accuracy {metrics['accuracy']:.3f}  "
        f"macro F1 {metrics['macro_f1']:.3f}  polarity {metrics['polarity_macro_f1']:.3f}  "
        f"calibration {metrics['calibration_error']:.3f}"
    )
    aspect_report = metrics["aspects"]
    if aspect_report is not None and "all" in aspect_report:
        # ty narrows `in` on the empty Nothing to a TypedDict without the other keys.
        beyond = aspect_report["beyond_the_first"]  # ty: ignore[invalid-typed-dict-key]
        print(
            f"  aspects: F1 {aspect_report['all']['f1']:.3f}, beyond the first subject "  # ty: ignore[not-subscriptable]
            f"F1 {beyond['f1'] or 0:.3f} on {beyond['covered']:,} covered"
        )
    answers = (
        "answers nothing at that accuracy"
        if not metrics["threshold_met"]
        else (
            f"answers {metrics['threshold_coverage']:.0%} of claims at "
            f"{metrics['threshold_accuracy']:.3f}"
        )
    )
    print(
        f"  abstains below {metrics['threshold']:.2f}: {answers}"
        f"{'' if metrics['threshold_met'] else f' (wanted {min_accuracy:.2f})'}",
        flush=True,
    )


def report_read_twice(twice: ReadTwice | Nothing) -> None:
    if "claims" in twice:
        print(
            f"  on the {twice['claims']:,} held-out claims read twice: "
            f"{twice['against_first']:.3f} against the first labeller, "  # ty: ignore[invalid-typed-dict-key]
            f"{twice['against_second']:.3f} against the second, "  # ty: ignore[invalid-typed-dict-key]
            f"{twice['against_either']:.3f} against either, "  # ty: ignore[invalid-typed-dict-key]
            f"{twice['where_both_agree']['accuracy'] or 0:.3f} on the "  # ty: ignore[invalid-typed-dict-key]
            f"{twice['where_both_agree']['claims']:,} they agree on"  # ty: ignore[invalid-typed-dict-key]
        )


def held_out(setup: Setup, metrics: Metrics) -> Metrics | None:
    args, data, model, device = setup.args, setup.data, setup.model, setup.device
    if not getattr(args, "held_out", True):
        return None
    on_test = Split(setup.loaders["test"], data.test)
    held = evaluate(model, on_test, device, data.subjects, args.min_accuracy)
    answers_on_test = confidence_of(model, setup.loaders["test"], device)
    truth = [data.subjects.index(claim.subject) for claim in data.test]
    at_threshold = selective(answers_on_test, truth, metrics["threshold"])
    held["at_validation_threshold"] = at_threshold
    print(
        f"held-out games: {at_threshold['coverage']:.0%} of claims answered at "
        f"{at_threshold['accuracy']:.3f}"
        if at_threshold["coverage"] > 0
        else "held-out games: nothing cleared the threshold"
    )
    report_read_twice(held["read_twice"])
    if (
        metrics["threshold_met"]
        and at_threshold["accuracy"] is not None
        and at_threshold["accuracy"] < args.min_accuracy
    ):
        print(
            f"  WARNING: the threshold promised {args.min_accuracy:.2f} and delivers "
            f"{at_threshold['accuracy']:.3f} on games it has never seen. The promise was "
            f"chosen on {len({claim.app_id for claim in data.validation}):,} validation games and "
            f"does not transfer; quote the held-out figure, not the validation one."
        )
    return held


def write_logits(setup: Setup, out_logits: Path) -> None:
    data, model, device = setup.data, setup.model, setup.device
    loader = setup.loaders["validation"]
    out_logits.parent.mkdir(parents=True, exist_ok=True)
    aspect_arrays: dict[str, Any] = {}
    if setup.args.aspects:
        answered = [setup.datasets["validation"].aspect_target(claim) for claim in data.validation]
        aspect_arrays = {
            "aspect_logits": aspect_logits_of(model, loader, device),
            "aspect_truth": np.stack([answer.numpy() for answer, _ in answered]),
            "aspect_known": np.stack([known.numpy() for _, known in answered]),
        }
    np.savez_compressed(
        out_logits,
        logits=logits_of(model, loader, device),
        truth=np.array([data.subjects.index(claim.subject) for claim in data.validation]),
        app_id=np.array([claim.app_id for claim in data.validation]),
        review_id=np.array([claim.review_id for claim in data.validation]),
        claim_index=np.array([claim.claim_index for claim in data.validation]),
        subjects=np.array(data.subjects),
        **aspect_arrays,
    )
    print(f"validation logits written to {out_logits}")


def record_of(
    setup: Setup,
    metrics: Metrics,
    held: Metrics | None,
    kept_epoch: int | None,
    elapsed: float,
) -> dict[str, Any]:
    args, data = setup.args, setup.data
    train, validation, test = data.train, data.validation, data.test
    record: dict[str, Any] = {
        "backbone": args.backbone,
        "epochs": args.epochs,
        "batch_size": args.batch_size,
        "accumulate": args.accumulate,
        "learning_rate": args.learning_rate,
        "max_length": args.max_length,
        "context": args.context,
        "seed": args.seed,
        "mark": args.mark,
        "prefix": args.prefix,
        "headset_marker": data.headset_marker,
        "balance": args.balance,
        "language_balance": args.language_balance,
        "only_language": args.only_language,
        "ambiguous_weight": args.ambiguous_weight,
        "split_wrong_weight": args.split_wrong_weight,
        "polarity_weight": args.polarity_weight,
        "second_weight": args.second_weight,
        "read_twice": sum(claim.second_subject is not None for claim in train),
        "error_reg": args.error_reg,
        "error_reg_margin": args.error_reg_margin if args.error_reg else None,
        "ema": args.ema,
        "kept_epoch": kept_epoch,
        "llrd": args.llrd,
        "rdrop": args.rdrop,
        "pooling": args.pooling,
        "aspects": args.aspects,
        "aspect_weight": args.aspect_weight if args.aspects else None,
        "lora_rank": args.lora_rank or None,
        "dtype": "bfloat16" if args.lora_rank else "float32",
        "pool": args.pool,
        "pool_targets": args.pool_targets,
        "pool_claims": setup.pool_claims,
        "pool_weight": args.pool_weight if args.pool else None,
        "pool_temperature": args.pool_temperature if args.pool else None,
        "split_seed": args.split_seed,
        "fold": args.fold,
        "folds": args.folds if args.fold is not None else None,
        "device": setup.device,
        "git_sha": git_sha(),
        "data_fingerprint": claimdata.fingerprint(data.claims),
        "labels_newer_than_export": len(data.newer),
        "claims": {"train": len(train), "validation": len(validation), "test": len(test)},
        "games": {
            "train": sorted({claim.app_id for claim in train}),
            "validation": sorted({claim.app_id for claim in validation}),
            "test": sorted({claim.app_id for claim in test}),
        },
        "subjects": data.subjects,
        "seconds": round(elapsed),
        "validation": metrics,
    }
    if held is not None:
        record["test"] = held
    return record


def write_run(setup: Setup, record: dict[str, Any]) -> None:
    args, model = setup.args, setup.model
    run_id = args.run_id or f"{args.backbone.replace('/', '-')}-{int(time.time())}"
    out = HERE / "runs" / run_id
    out.mkdir(parents=True, exist_ok=True)
    (out / "run.json").write_text(json.dumps(record, indent=2), encoding="utf-8")
    if args.save:
        if args.lora_rank:
            model.trunk = model.trunk.merge_and_unload()
        torch.save(model.state_dict(), out / "model.bin")
        save_pretrained(setup.tokenizer, out / "tokenizer")
    print(f"\nwritten to {out}")


def run(args: argparse.Namespace) -> dict[str, Any]:
    manual_seed(args.seed)
    np.random.seed(args.seed)  # ruff: ignore[numpy-legacy-random] seeds the global generator that library code draws from

    data = labelled(args)
    micro = micro_batch(args)

    device = "cuda" if torch.cuda.is_available() else "cpu"
    hold_card_memory(args.card_memory, device)
    refuse_graphs(args, device)
    tokenizer: PreTrainedTokenizerBase = backbones.load(AutoTokenizer, args.backbone)
    refuse_averaging(args)
    model = prepared_reader(args, data.subjects, tokenizer, device)
    datasets, loaders = split_loaders(args, data, tokenizer, micro, device)
    taught_batches, pool_claims = taught_batches_of(args, data, tokenizer, micro)
    setup = Setup(
        args=args,
        data=data,
        tokenizer=tokenizer,
        model=model,
        device=device,
        datasets=datasets,
        loaders=loaders,
        taught_batches=taught_batches,
        pool_claims=pool_claims,
    )

    per_epoch = math.ceil(len(loaders["train"]) / args.accumulate)
    optimisation = optimisation_for(setup, per_epoch * args.epochs)
    weights = class_weights(data, device)
    passes = training_passes(setup, micro)
    training = Training(
        setup=setup,
        optimisation=optimisation,
        passes=passes,
        class_weights=weights,
        # A graph replays under an autocast that caches no casts, since a cast cached at
        # recording would be a buffer the replay never refills.
        autocast_options={
            "enabled": device == "cuda",
            "dtype": torch.bfloat16,
            "cache_enabled": not args.cuda_graphs,
        },
        per_epoch=per_epoch,
    )

    best = BestEpoch() if args.keep_best else None
    started = time.time()
    on_validation = Split(loaders["validation"], data.validation)
    for epoch in range(args.epochs):
        train_epoch(training, epoch)
        metrics = evaluate(model, on_validation, device, data.subjects, args.min_accuracy)
        report_epoch(metrics, epoch, args.min_accuracy)
        if best is not None and best.offer(metrics["macro_f1"], epoch + 1, model):
            print(f"  best so far: epoch {epoch + 1:,}, kept", flush=True)

    if best is not None:
        best.restore(model)
        print(f"kept epoch {best.epoch:,} of {args.epochs:,}: validation macro F1 {best.score:.3f}")

    if optimisation.averaged is not None:
        averaged_module: torch.nn.Module = optimisation.averaged.module
        model.load_state_dict(averaged_module.state_dict())

    metrics = evaluate(model, on_validation, device, data.subjects, args.min_accuracy)
    held = held_out(setup, metrics)
    if args.save_logits:
        write_logits(setup, Path(args.save_logits))

    elapsed = time.time() - started
    record = record_of(setup, metrics, held, best.epoch if best is not None else None, elapsed)
    write_run(setup, record)
    return record


def parse() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", default=str(HERE / "data" / "claims.jsonl"))
    parser.add_argument(
        "--backbone",
        default="xlm-roberta-base",
        help="a model pinned in backbones.py, or a directory such as the one tapt.py writes",
    )
    parser.add_argument("--epochs", type=int, default=4)
    parser.add_argument("--batch-size", type=int, default=32)
    parser.add_argument(
        "--accumulate",
        type=int,
        default=1,
        help="split each batch into this many passes before the optimiser steps. The batch the "
        "model learns from is unchanged, so a run that will not fit on the card at a longer "
        "window stays comparable with one that does; halving the batch instead would move two "
        "things at once and answer neither.",
    )
    parser.add_argument("--learning-rate", type=float, default=2e-5)
    parser.add_argument("--max-length", type=int, default=128)
    parser.add_argument("--polarity-weight", type=float, default=0.5)
    parser.add_argument(
        "--aspects",
        action="store_true",
        help="train an aspect head beside the subject head, answering for every subject whether "
        "the claim covers it and with what polarity",
    )
    parser.add_argument("--aspect-weight", type=float, default=1.0)
    parser.add_argument(
        "--ema",
        type=float,
        default=0.0,
        help="keep an exponential average of the weights at this decay per step and ship that "
        "instead of the last step; 0 switches it off",
    )
    parser.add_argument(
        "--keep-best",
        action="store_true",
        help="ship the weights of the epoch with the best validation macro F1 rather than the "
        "last epoch's",
    )
    parser.add_argument(
        "--llrd",
        type=float,
        default=1.0,
        help="layer-wise learning-rate decay: each encoder layer trains at this factor of the "
        "rate of the layer above it, the heads at the full rate; 1 is one rate for all",
    )
    parser.add_argument(
        "--rdrop",
        type=float,
        default=0.0,
        help="pass each batch through the dropout twice and charge the two answers this much "
        "for disagreeing; 0 is off. Doubles the passes, so halve the micro-batch with "
        "--accumulate 2 to keep the card's memory where it was.",
    )
    parser.add_argument(
        "--lora-rank",
        type=int,
        default=0,
        help="teach the backbone through low-rank adapters of this rank on every linear layer, "
        "with the base held in bf16 and gradient checkpointing on; 0 fine-tunes it whole. For a "
        "teacher too large to fine-tune on the card, read by teach.py and never exported.",
    )
    parser.add_argument(
        "--second-weight",
        type=float,
        default=0.0,
        help="on a claim read twice, this share of the target is the second labeller's answer "
        "and the rest the first's; 0 is off and learns the first answer alone. The export "
        "carries the second reading beside the first wherever a set has one.",
    )
    parser.add_argument(
        "--error-reg",
        type=float,
        default=0.0,
        help="charge the subject head this much for being surer of a wrong claim in the batch "
        "than of a right one (Xin et al. ACL 2021); 0 is off. Aimed at the abstention rule "
        "rather than at accuracy: it asks the confidence to rank, which is what coverage at a "
        "promised accuracy is made of.",
    )
    parser.add_argument(
        "--error-reg-margin",
        type=float,
        default=0.0,
        help="how far below a right claim's confidence a wrong one has to sit before the "
        "charge stops. 0 asks only for the order.",
    )
    parser.add_argument(
        "--pooling",
        choices=("mean", "last"),
        default="mean",
        help="how the trunk's states become one vector: the mean over the claim, or the last "
        "token, which is the only one that has seen the whole claim under a causal mask",
    )
    parser.add_argument(
        "--pool",
        default=None,
        help="unlabelled claims from `steamgauge export-pool`, learned from through a "
        "teacher's answers on them (--pool-targets, written by teach.py). One pool batch is "
        "read beside every labelled batch, so the labels and the teacher pull at once.",
    )
    parser.add_argument("--pool-targets", default=None)
    parser.add_argument(
        "--pool-weight",
        type=float,
        default=1.0,
        help="what a pool batch's disagreement with the teacher costs against a labelled "
        "batch's disagreement with its labels",
    )
    parser.add_argument(
        "--pool-temperature",
        type=float,
        default=1.0,
        help="flatten the teacher's and the student's distributions by this before comparing "
        "them, so the ranking of the wrong answers is learned too; 1 compares them as they are",
    )
    parser.add_argument(
        "--pool-batch-size",
        type=int,
        default=None,
        help="pool claims read per optimiser step; the labelled micro-batch's size unless set",
    )
    parser.add_argument(
        "--card-share",
        type=float,
        default=1.0,
        help="the share of the card's time the run may take, for a card other work is using: "
        "0.5 rests after each batch as long as the batch kept the card busy. Changes nothing "
        "the run learns, only how long it takes. It yields no memory: --card-memory does",
    )
    parser.add_argument(
        "--card-memory",
        type=float,
        default=None,
        help="the most the run may keep on the card, in GB, for a card other work is using. Above "
        "what the run needs live it changes nothing the run learns; below it the run fails",
    )
    parser.add_argument(
        "--recompute-activations",
        action="store_true",
        help="keep no activations on the card between the forward pass and the backward, "
        "computing them again instead: the same gradient for about a third more compute",
    )
    parser.add_argument(
        "--average-on-host",
        action="store_true",
        help="keep the averaged weights (--ema) in the machine's memory rather than on the "
        "card: the same average, a copy of every weight off the card",
    )
    parser.add_argument(
        "--cuda-graphs",
        action="store_true",
        help="record each training pass, forward and backward, as a CUDA graph and replay it: "
        "one launch a pass rather than thousands from Python, so the card runs at its own pace "
        "whatever holds the processor. Drops each epoch's short last batch",
    )
    parser.add_argument("--split-seed", type=int, default=1)
    parser.add_argument(
        "--seed",
        type=int,
        default=1,
        help="seeds the head initialisation and the shuffle, so a run can be repeated. Not "
        "the split seed: which games are held out is a separate decision and never moves.",
    )
    parser.add_argument(
        "--min-accuracy",
        type=float,
        default=0.75,
        help="how often the model must be right on the claims it does answer. The abstention "
        "threshold is the one giving the most coverage at this accuracy; if none reaches it, "
        "that is recorded rather than lowered to whatever the model can manage.",
    )
    parser.add_argument(
        "--context",
        action="store_true",
        help="read each claim with the review around it, as the labeller did, rather than "
        "the claim alone. Costs tokens per claim and therefore throughput; the question is "
        "whether a claim that cannot be answered alone stops being one.",
    )
    parser.add_argument(
        "--train-games",
        type=int,
        default=0,
        help="train on only this many of the training games, chosen in a fixed hash order so "
        "that every run of a learning curve uses the same ones. The validation and held-out "
        "games are untouched, so the curve is read against one unmoving test set.",
    )
    parser.add_argument(
        "--mark",
        action="store_true",
        help="mark the claim where it sits inside its window, as well as giving it as the "
        "first sequence. A pair alone says what the claim is and what surrounds it, but not "
        "which sentence of the surroundings is the one being asked about.",
    )
    parser.add_argument(
        "--prefix",
        action="store_true",
        help="write the pair the way `multilingual-e5-*` was pre-trained on it, as "
        '"query: <claim>" and "passage: <window>". A property of that family of backbones '
        "rather than of this task, so it is off unless asked for.",
    )
    parser.add_argument(
        "--balance",
        type=float,
        default=0.0,
        help="how hard to weight rare subjects up, as an exponent on the ratio between a "
        "subject's count and the commonest subject's. 0 is off, 1 is full inverse frequency, "
        "0.5 is the square root of it. Macro F1 is the figure this moves.",
    )
    parser.add_argument(
        "--only-language",
        action="append",
        default=[],
        help="train and measure on these languages alone, repeated once per language. For "
        "answering whether the multilingual half of the set costs the English half anything, "
        "which is a question about what to ship rather than a way to ship it.",
    )
    parser.add_argument(
        "--language-balance",
        type=float,
        default=0.0,
        help="the same exponent for the language a claim is written in. The set is 71%% "
        "English against a library that is 52.5%%, and the reader reads Simplified Chinese "
        "and Korean measurably worse than English. `training/language.py` is the figure this "
        "is meant to move.",
    )
    parser.add_argument(
        "--ambiguous-weight",
        type=float,
        default=1.0,
        help="what a claim the labeller called genuinely contested is worth in the loss. "
        "Nearly a third of the set is flagged, and the sheet does not settle those "
        "boundaries, so training on them at full weight teaches a confident coin toss.",
    )
    parser.add_argument(
        "--split-wrong-weight",
        type=float,
        default=1.0,
        help="what a claim the labeller called mis-cut is worth in the loss. A sixth of the "
        "set is flagged: two points stuck together, or half of one.",
    )
    parser.add_argument(
        "--fold",
        type=int,
        default=None,
        help="hold out this cross-validation fold instead of the usual validation games. The "
        "held-out games stay held out. Four validation games cannot settle an abstention rule: "
        "the interval around a coverage figure measured on them is wider than every "
        "difference worth deciding. Run every fold and pool what each held out.",
    )
    parser.add_argument("--folds", type=int, default=5)
    parser.add_argument(
        "--save-logits",
        default=None,
        help="write the validation claims' subject logits, with their game, review and claim "
        "index, to this .npz. What the confidence and threshold study reads.",
    )
    parser.add_argument("--run-id", default=None)
    parser.add_argument("--save", action="store_true")
    parser.add_argument(
        "--no-held-out",
        dest="held_out",
        action="store_false",
        help="leave the held-out games unread. For runs that compare configurations against each "
        "other: a set used to choose between models cannot also say how the chosen one does.",
    )
    return parser.parse_args()


if __name__ == "__main__":
    run(parse())
