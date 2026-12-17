"""What the trained reader has to beat, measured the same way it is.

Three baselines over the same split, the same games and the same selective-prediction
protocol, because a number with nothing beside it says only that the thing runs:

- **The commonest subject.** The floor. Anything that cannot beat it has learned nothing, and
  on a set where one subject is a quarter of the claims it is not as low a floor as it sounds.
- **Bag of words.** TF-IDF over words and character n-grams into a linear model. Multilingual
  by accident rather than by design, trains in seconds, and is the honest thing to beat: if a
  278M-parameter encoder cannot clear it, it is not earning its electricity.
- **Nearest subject centroid over the untuned backbone.** What this project did before it
  trained anything, and the reason it stopped: cosine distance to a prototype has no way to
  say "this is about nothing", so it answers every claim including "gfg".

    python baseline.py
    python baseline.py --held-out
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import TYPE_CHECKING, Any, cast

import numpy as np
import torch
from sklearn.feature_extraction.text import TfidfVectorizer
from sklearn.linear_model import LogisticRegression
from sklearn.pipeline import FeatureUnion
from transformers import AutoModel, AutoTokenizer

import backbones
import claimdata
from train import area_under_risk_coverage, macro_f1, risk_coverage

if TYPE_CHECKING:
    from collections.abc import Callable, Sequence

    import numpy.typing as npt

    from train import FloatArray, IntArray

    Predictor = Callable[
        [Sequence[claimdata.Claim], Sequence[claimdata.Claim], list[str]],
        tuple[FloatArray, IntArray],
    ]

HERE = Path(__file__).resolve().parent
CENTROID_MAX_LENGTH = 128
CENTROID_SHARPNESS = 20.0


def scored(
    confidence: npt.ArrayLike,
    predicted: npt.ArrayLike,
    truth: npt.ArrayLike,
    subjects: Sequence[str],
    min_accuracy: float,
) -> dict[str, Any]:
    truth = np.asarray(truth)
    correct = (np.asarray(predicted) == truth).astype(float)
    curve, chosen = risk_coverage(np.asarray(confidence), correct, min_accuracy)
    return {
        "accuracy": float(correct.mean()),
        "macro_f1": macro_f1(truth, np.asarray(predicted), subjects)[0],
        "aurc": area_under_risk_coverage(np.asarray(confidence), correct),
        "threshold": chosen["threshold"],
        "threshold_coverage": chosen["coverage"],
        "threshold_accuracy": chosen["accuracy"],
        "threshold_met": chosen["met"],
        "risk_coverage": curve,
    }


def commonest(
    train: Sequence[claimdata.Claim], held: Sequence[claimdata.Claim], subjects: list[str]
) -> tuple[FloatArray, IntArray]:
    counts = np.bincount([subjects.index(c.subject) for c in train], minlength=len(subjects))
    best = int(counts.argmax())
    share = float(counts[best] / counts.sum())
    return np.full(len(held), share), np.full(len(held), best)


def bag_of_words(
    train: Sequence[claimdata.Claim], held: Sequence[claimdata.Claim], subjects: list[str]
) -> tuple[FloatArray, IntArray]:
    features = FeatureUnion(
        [
            ("word", TfidfVectorizer(ngram_range=(1, 2), min_df=2, sublinear_tf=True)),
            (
                "char",
                TfidfVectorizer(
                    analyzer="char_wb", ngram_range=(3, 5), min_df=3, sublinear_tf=True
                ),
            ),
        ]
    )
    x = features.fit_transform([c.text for c in train])
    y = [subjects.index(c.subject) for c in train]
    model = LogisticRegression(max_iter=2000, C=4.0, class_weight="balanced")
    model.fit(x, y)
    probabilities = model.predict_proba(features.transform([c.text for c in held]))
    order = model.classes_
    return probabilities.max(axis=1), order[probabilities.argmax(axis=1)]


def centroids(
    train: Sequence[claimdata.Claim],
    held: Sequence[claimdata.Claim],
    subjects: list[str],
    backbone: str,
    batch_size: int = 64,
) -> tuple[FloatArray, IntArray]:
    device = "cuda" if torch.cuda.is_available() else "cpu"
    tokenizer = backbones.load(AutoTokenizer, backbone)
    # Typed as a plain module because transformers wraps `to` in a decorator pyright cannot read.
    encoder = cast("torch.nn.Module", backbones.load(AutoModel, backbone)).to(device).eval()

    def embed(claims: Sequence[claimdata.Claim]) -> FloatArray:
        out: list[torch.Tensor] = []
        with torch.inference_mode():
            for at in range(0, len(claims), batch_size):
                chunk = [c.text for c in claims[at : at + batch_size]]
                fed = tokenizer(
                    chunk,
                    padding=True,
                    truncation=True,
                    max_length=CENTROID_MAX_LENGTH,
                    return_tensors="pt",
                ).to(device)
                hidden: torch.Tensor = encoder(**fed).last_hidden_state
                mask = cast("torch.Tensor", fed["attention_mask"]).unsqueeze(-1).float()
                pooled = (hidden * mask).sum(1) / mask.sum(1).clamp(min=1e-9)
                out.append(torch.nn.functional.normalize(pooled, dim=1).float().cpu())
        return torch.cat(out).numpy()

    trained = embed(train)
    middles = np.zeros((len(subjects), trained.shape[1]), dtype=np.float32)
    for index, name in enumerate(subjects):
        rows = [at for at, claim in enumerate(train) if claim.subject == name]
        if rows:
            middles[index] = trained[rows].mean(axis=0)
    middles /= np.linalg.norm(middles, axis=1, keepdims=True).clip(min=1e-9)

    similarity = embed(held) @ middles.T
    exponent = np.exp((similarity - similarity.max(axis=1, keepdims=True)) * CENTROID_SHARPNESS)
    probabilities = exponent / exponent.sum(axis=1, keepdims=True)
    return probabilities.max(axis=1), probabilities.argmax(axis=1)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", default=str(HERE / "data" / "claims.jsonl"))
    parser.add_argument("--backbone", default="Alibaba-NLP/gte-multilingual-base")
    parser.add_argument("--split-seed", type=int, default=1)
    parser.add_argument("--min-accuracy", type=float, default=0.75)
    parser.add_argument(
        "--held-out",
        action="store_true",
        help="score against the held-out games rather than the validation ones. A set used to "
        "choose between models cannot also say how the chosen one does, and these baselines "
        "choose nothing, so the held-out set is the right one to quote them on.",
    )
    parser.add_argument(
        "--key",
        default=None,
        help="score on exactly the claims in a frontier key rather than on a whole split. A "
        "stratified sample of twenty a subject and a natural distribution that is a quarter "
        "`verdict` are two different questions, and a table with a row from each is not a "
        "comparison however carefully each row was measured.",
    )
    parser.add_argument("--out", default=None)
    args = parser.parse_args()

    claims = claimdata.load(args.data)
    train, validation, test = claimdata.split_by_game(claims, seed=args.split_seed)
    held = test if args.held_out else validation
    if args.key:
        by_claim = {(one.app_id, one.review_id, one.claim_index): one for one in claims}
        keyed = [
            (row["app_id"], row["review_id"], row["claim_index"])
            for row in json.loads(Path(args.key).read_text(encoding="utf-8"))
        ]
        held = [by_claim[at] for at in keyed if at in by_claim]
        print(f"{len(keyed) - len(held):,} key claims this export no longer cuts, left out")
    subjects = claimdata.subjects_in(claims)
    truth = [subjects.index(claim.subject) for claim in held]

    print(f"{len(train):,} training claims, {len(held):,} held out")
    print(f"games held out: {sorted({claim.app_id for claim in held})}")

    results: list[dict[str, Any]] = []
    runs: tuple[tuple[str, Predictor], ...] = (
        ("commonest subject", commonest),
        ("bag of words", bag_of_words),
        ("nearest centroid", lambda a, b, c: centroids(a, b, c, args.backbone)),
    )
    for name, run in runs:
        confidence, predicted = run(train, held, subjects)
        results.append(
            {"name": name, **scored(confidence, predicted, truth, subjects, args.min_accuracy)}
        )
        last = results[-1]
        answered = (
            f"{last['threshold_coverage']:.0%} at {last['threshold_accuracy']:.3f}"
            if last["threshold_met"]
            else "never reaches the promise"
        )
        print(
            f"{name:<20} accuracy {last['accuracy']:.3f}  macro F1 {last['macro_f1']:.3f}  "
            f"AURC {last['aurc']:.3f}  answers {answered}"
        )

    if args.out:
        Path(args.out).write_text(
            json.dumps(
                {
                    "held_out": (
                        "frontier sample"
                        if args.key
                        else "held-out"
                        if args.held_out
                        else "validation"
                    ),
                    "games": sorted({claim.app_id for claim in held}),
                    "claims": len(held),
                    "data_fingerprint": claimdata.fingerprint(claims),
                    "baselines": results,
                },
                indent=2,
            ),
            encoding="utf-8",
        )


if __name__ == "__main__":
    main()
