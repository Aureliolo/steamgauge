"""Loading labelled claims, and splitting them so a number means something.

Games are split whole, because claims from one game are not independent and a random split would
put a reviewer's words on both sides. Validation is what every choice is made against. Test is
held out and read once, at the end.
"""

from __future__ import annotations

import hashlib
import json
import random
from dataclasses import dataclass
from pathlib import Path

SUBJECTS: list[str] = []  # filled from the data, then asserted against the sheet
POLARITIES = ["praise", "complaint", "neutral"]
DEFAULT_WEIGHT = 0.7
CONFIDENCE_WEIGHT = {"high": 1.0, "medium": DEFAULT_WEIGHT, "low": 0.4}
# Fewer games than this cannot be split into train, validation and test by game.
MIN_GAMES_TO_SPLIT = 3


@dataclass(frozen=True)
class Claim:
    text: str
    review: str
    review_offset: int
    subject: str
    polarity: str
    confidence: str
    ambiguous: bool
    ironic: bool
    split_wrong: bool
    language: str
    app_id: int
    review_id: str
    claim_index: int
    subset: str
    # A second labeller's answer to the same claim, where the set was read twice. A difference
    # means the sheet did not settle it.
    second_subject: str | None = None
    second_polarity: str | None = None
    # Whether the store lists the game as VR-only: the one game fact the labeller, and so the
    # model, is told. None in an export written before it was recorded.
    headset_only: bool | None = None
    # Every other subject the claim covers, as (subject, polarity) pairs. None means the sheet
    # did not ask, which is not the same as none: silence is not absence.
    also: tuple[tuple[str, str], ...] | None = None

    def covers(self) -> dict[str, str] | None:
        """Every subject the claim covers with its polarity, or None if only the first is known."""
        if self.also is None:
            return None
        return {self.subject: self.polarity, **dict(self.also)}

    @property
    def weight(self) -> float:
        """The labeller's confidence as a loss weight.

        A truthful "low" is worth more than a confident wrong answer, so it is down-weighted
        rather than dropped.
        """
        return CONFIDENCE_WEIGHT.get(self.confidence, DEFAULT_WEIGHT)


def _offset_in(review: str, claim: str, exported: int | None) -> int:
    """Where the claim starts in the review, as a Python string index.

    The exporter counts bytes. Searching for the text is the fallback for older label sets and
    finds the first copy of a repeated claim.
    """
    if exported is None:
        return review.find(claim)
    return len(review.encode("utf-8")[:exported].decode("utf-8", "ignore"))


def load(path: str | Path) -> list[Claim]:
    claims: list[Claim] = []
    with Path(path).open(encoding="utf-8") as handle:
        for line in handle:
            if not line.strip():
                continue
            row = json.loads(line)
            claims.append(
                Claim(
                    text=row["text"],
                    review=row.get("review") or row["text"],
                    review_offset=_offset_in(
                        row.get("review") or row["text"], row["text"], row.get("review_offset")
                    ),
                    subject=row["subject"],
                    polarity=row.get("polarity", "neutral"),
                    confidence=row.get("confidence", "medium"),
                    ambiguous=bool(row.get("ambiguous")),
                    ironic=bool(row.get("ironic")),
                    split_wrong=bool(row.get("split_wrong")),
                    language=row.get("language", ""),
                    app_id=int(row["app_id"]),
                    review_id=str(row["review_id"]),
                    claim_index=int(row["claim_index"]),
                    subset=row.get("subset", "stratified"),
                    second_subject=row.get("second_subject"),
                    second_polarity=row.get("second_polarity"),
                    headset_only=row.get("headset_only"),
                    also=(
                        None
                        if row.get("also") is None
                        else tuple((other["subject"], other["polarity"]) for other in row["also"])
                    ),
                )
            )
    if not claims:
        msg = f"{path} holds no labels; run `steamgauge export-training` first"
        raise SystemExit(msg)
    return claims


def headset_told(claims: list[Claim]) -> bool:
    """Whether the model is told which games are VR-only.

    All or nothing: a game missing the fact would read as played on a screen, a guess the label
    never made. An export that predates the fact carries it for none.
    """
    missing = sorted({claim.app_id for claim in claims if claim.headset_only is None})
    if len(missing) == len({claim.app_id for claim in claims}):
        return False
    if missing:
        msg = (
            f"the export says whether a game is played in a headset for some games and not for "
            f"{', '.join(map(str, missing))}; `steamgauge store-facts` and export again"
        )
        raise SystemExit(msg)
    return True


def labels_newer_than(export: str | Path, reference: str | Path) -> list[Path]:
    """The label files written after the export was, which the export therefore lacks.

    The file's own age is the only sign that an export on disk is stale.
    """
    export = Path(export)
    if not export.is_file():
        return []
    written = export.stat().st_mtime
    return sorted(
        path for path in Path(reference).glob("**/labels.json") if path.stat().st_mtime > written
    )


def load_pool(path: str | Path) -> list[Claim]:
    """Reads the JSONL that `steamgauge export-pool` writes: claims nobody has labelled.

    A blank subject never reaches a loss: a pool row is scored against a teacher's answer.
    """
    claims: list[Claim] = []
    with Path(path).open(encoding="utf-8") as handle:
        for line in handle:
            if not line.strip():
                continue
            row = json.loads(line)
            claims.append(
                Claim(
                    text=row["text"],
                    review=row["review"],
                    review_offset=_offset_in(row["review"], row["text"], row["review_offset"]),
                    subject="",
                    polarity="neutral",
                    confidence="high",
                    ambiguous=False,
                    ironic=False,
                    split_wrong=False,
                    language=row.get("language", ""),
                    app_id=int(row["app_id"]),
                    review_id=str(row["review_id"]),
                    claim_index=int(row["claim_index"]),
                    subset=row.get("subset", "pool"),
                    headset_only=row.get("headset_only"),
                )
            )
    if not claims:
        msg = f"{path} holds no claims; run `steamgauge export-pool` first"
        raise SystemExit(msg)
    return claims


def fingerprint(claims: list[Claim]) -> str:
    """A hash of the label set, recorded with every run so two runs' data can be told apart."""
    digest = hashlib.sha256()
    for claim in sorted(claims, key=lambda c: (c.app_id, c.review_id, c.claim_index)):
        digest.update(
            f"{claim.app_id}/{claim.review_id}/{claim.claim_index}/{claim.subject}/"
            f"{claim.polarity}/{claim.confidence}\n".encode()
        )
    return digest.hexdigest()[:16]


@dataclass(frozen=True)
class Shares:
    test: float = 0.2
    validation: float = 0.15


DEFAULT_SHARES = Shares()


def split_by_game(
    claims: list[Claim],
    seed: int = 1,
    shares: Shares = DEFAULT_SHARES,
    fold: int | None = None,
    folds: int = 5,
) -> tuple[list[Claim], list[Claim], list[Claim]]:
    """Splits whole games, never claims, so a score is about a game nobody trained on.

    Below the minimum game count it holds out reviews instead, a weaker guarantee. A `fold`
    replaces validation with one cross-validation fold of the non-held-out games.
    """
    games = sorted({claim.app_id for claim in claims})
    if len(games) < MIN_GAMES_TO_SPLIT:
        return _split_by_review(claims, seed, shares)

    # A game's role comes from its own id and the seed, never from which other games are
    # labelled, so adding a game cannot change which games the model is measured on. Fixed hash
    # thresholds hold the shares only in expectation, so the floor below keeps a set from none.
    placed = {app_id: place(app_id, seed) for app_id in games}
    test_share = shares.test
    test_games = {app_id for app_id, at in placed.items() if at < test_share}
    validation_games = {
        app_id for app_id, at in placed.items() if test_share <= at < test_share + shares.validation
    }
    ranked = sorted(games, key=lambda app_id: placed[app_id])
    if not test_games:
        test_games = {ranked[0]}
        validation_games.discard(ranked[0])
    if not validation_games:
        for app_id in ranked:
            if app_id not in test_games:
                validation_games = {app_id}
                break

    if fold is not None:
        assigned = folds_over([app_id for app_id in games if app_id not in test_games], seed, folds)
        validation_games = {app_id for app_id, at in assigned.items() if at == fold}

    train: list[Claim] = []
    validation: list[Claim] = []
    test: list[Claim] = []
    for claim in claims:
        if claim.app_id in test_games:
            test.append(claim)
        elif claim.app_id in validation_games:
            validation.append(claim)
        else:
            train.append(claim)
    return train, validation, test


def folds_over(games: list[int], seed: int, folds: int) -> dict[int, int]:
    """Deals the games into cross-validation folds, round-robin in hash order.

    Unlike the held-out and validation roles, a fold need not depend on the game alone, and
    hashing each game independently can leave a fold empty. Adding a game reshuffles the folds.
    """
    ordered = sorted(
        games, key=lambda app_id: hashlib.sha256(f"fold:{seed}:{app_id}".encode()).digest()
    )
    return {app_id: at % max(folds, 1) for at, app_id in enumerate(ordered)}


def place(app_id: int, seed: int) -> float:
    """Where a game sits in [0, 1), from its id and the seed alone.

    SHA-256, because Python's string hash is salted per process.
    """
    digest = hashlib.sha256(f"{seed}:{app_id}".encode()).digest()
    return int.from_bytes(digest[:8], "big") / 2**64


def _split_by_review(
    claims: list[Claim], seed: int, shares: Shares
) -> tuple[list[Claim], list[Claim], list[Claim]]:
    reviews = sorted({(claim.app_id, claim.review_id) for claim in claims})
    shuffled = list(reviews)
    random.Random(seed).shuffle(shuffled)  # ruff: ignore[suspicious-non-cryptographic-random-usage] a reproducible split, not a secret

    held = max(1, round(len(shuffled) * shares.test))
    checked = max(1, round(len(shuffled) * shares.validation))
    test_reviews = set(shuffled[:held])
    validation_reviews = set(shuffled[held : held + checked])

    train: list[Claim] = []
    validation: list[Claim] = []
    test: list[Claim] = []
    for claim in claims:
        key = (claim.app_id, claim.review_id)
        if key in test_reviews:
            test.append(claim)
        elif key in validation_reviews:
            validation.append(claim)
        else:
            train.append(claim)
    return train, validation, test


def subjects_in(claims: list[Claim]) -> list[str]:
    return sorted({claim.subject for claim in claims})


def distribution(claims: list[Claim]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for claim in claims:
        counts[claim.subject] = counts.get(claim.subject, 0) + 1
    return dict(sorted(counts.items(), key=lambda pair: -pair[1]))


def summarise(claims: list[Claim]) -> str:
    languages: dict[str, int] = {}
    for claim in claims:
        languages[claim.language] = languages.get(claim.language, 0) + 1
    top = ", ".join(
        f"{name} {count:,}" for name, count in sorted(languages.items(), key=lambda p: -p[1])[:6]
    )
    contested = sum(1 for claim in claims if claim.ambiguous)
    miscut = sum(1 for claim in claims if claim.split_wrong)
    return (
        f"{len(claims):,} claims from {len({c.app_id for c in claims}):,} games\n"
        f"  languages: {top}\n"
        f"  contested: {contested:,} ({contested / len(claims):.1%})\n"
        f"  mis-split: {miscut:,} ({miscut / len(claims):.1%})\n"
        f"  subjects:  {len(subjects_in(claims)):,}"
    )
