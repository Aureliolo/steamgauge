"""The reader in each size, measured one way, as one table for the docs and every model card.

The figures live in `reference/reader-sizes.json` and nowhere else. The table in
`docs/accuracy.md` and the table on each size's model card are both rendered from that file, so
the page somebody reads on the Hugging Face hub and the one in the repository cannot say
different things.

    python sizes.py            prints the table
    python sizes.py --write    writes it into docs/accuracy.md between its markers
"""

from __future__ import annotations

import argparse
import json
import re
import textwrap
from pathlib import Path
from typing import TypedDict, cast

REPO = Path(__file__).resolve().parent.parent
SIZES = REPO / "reference" / "reader-sizes.json"
AGREEMENT = REPO / "reference" / "people-agreement.json"
HTML_RS = REPO / "crates" / "steamgauge-core" / "src" / "html.rs"
PAGE = REPO / "docs" / "accuracy.md"
OPENS = "<!-- reader sizes: rendered from reference/reader-sizes.json by training/sizes.py -->"
CLOSES = "<!-- end of reader sizes -->"
# The page's prose width, which its Markdown lint holds every line but a table row to.
WIDTH = 100
BILLION = 1e9
MILLION = 1e6
THOUSAND = 1000
MIB_IN_MB = 1.048576
TEN = 10
HUNDRED = 100


class Agreement(TypedDict):
    comparison: str
    language: str
    claims: int
    agreement: float
    interval: list[int] | None


class Person(TypedDict):
    who: str
    language: str
    claims: int
    answered: int
    right: int
    interval: list[int]


class Size(TypedDict):
    name: str
    ships: bool
    run: str
    backbone: str
    parameters: int
    download_mib: int
    right_at_80: float | None
    right_at_90: float | None
    card_mib: int | None
    card_seconds: float | None
    processor_seconds: float | None
    people: list[Person]


class Measured(TypedDict):
    frontier: str
    card: str
    processor: str


class Timed(TypedDict):
    card: int
    processor: int


class Sizes(TypedDict):
    measured: Measured
    claims: Timed
    sizes: list[Size]


def _parameters(count: int) -> str:
    return f"{count / BILLION:.1f}B" if count >= BILLION else f"{count / MILLION:.0f}M"


def _download(mib: int) -> str:
    megabytes = mib * MIB_IN_MB
    return f"{megabytes / THOUSAND:.1f} GB" if megabytes >= THOUSAND else f"{megabytes:.0f} MB"


def _share(value: float | None) -> str:
    return "pending" if value is None else f"{value:.1%}"


def _rate(claims: int, seconds: float | None) -> str:
    if not seconds:
        return "pending"
    rate = claims / seconds
    if rate >= HUNDRED:
        return f"{round(rate, -1):,.0f}"
    return f"{rate:.0f}" if rate >= TEN else f"{rate:.1f}"


def table(sizes: Sizes) -> str:
    measured = sizes["measured"]
    rows = [
        (
            "| Reader | Parameters | Download | Accuracy at 80% coverage | Accuracy at 90% "
            "coverage | Claims a second on a GPU | Claims a second on a CPU |"
        ),
        "|---|---|---|---|---|---|---|",
    ]
    for size in sizes["sizes"]:
        if not size["ships"]:
            continue
        rows.append(
            f"| {size['name']} | {_parameters(size['parameters'])} "
            f"| {_download(size['download_mib'])} "
            f"| {_share(size['right_at_80'])} | {_share(size['right_at_90'])} "
            f"| {_rate(sizes['claims']['card'], size['card_seconds'])} "
            f"| {_rate(sizes['claims']['processor'], size['processor_seconds'])} |"
        )
    notes = [
        f"- **Accuracy at a coverage:** {measured['frontier']}",
        f"- **Claims a second on a GPU:** {measured['card']}",
        f"- **Claims a second on a CPU:** {measured['processor']}",
    ]
    wrapped = [
        textwrap.fill(
            note,
            width=WIDTH,
            subsequent_indent="  ",
            break_long_words=False,
            break_on_hyphens=False,
        )
        for note in notes
    ]
    return "\n".join([*rows, "", *wrapped])


def language_names() -> dict[str, tuple[str, str]]:
    source = HTML_RS.read_text(encoding="utf-8")
    block = source.split("const LANGUAGES: [", 1)[1].split("];", 1)[0]
    return {
        steam: (code, name)
        for steam, code, name in re.findall(r'\("([^"]+)", "([^"]+)", "([^"]+)"\)', block)
    }


def people_agreement() -> list[Agreement]:
    return cast("list[Agreement]", json.loads(AGREEMENT.read_text(encoding="utf-8")))


def load(path: Path = SIZES) -> Sizes:
    return cast("Sizes", json.loads(path.read_text(encoding="utf-8")))


def in_page(text: str, rendered: str) -> str:
    start, end = text.index(OPENS), text.index(CLOSES)
    return text[: start + len(OPENS)] + "\n" + rendered + "\n" + text[end:]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--write", action="store_true", help="write the table into docs/accuracy.md"
    )
    args = parser.parse_args()
    rendered = table(load())
    if args.write:
        PAGE.write_text(
            in_page(PAGE.read_text(encoding="utf-8"), rendered), encoding="utf-8", newline="\n"
        )
    else:
        print(rendered)


if __name__ == "__main__":
    main()
