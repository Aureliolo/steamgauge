"""The sizes table is one table: the docs' is the one the data file renders."""

from __future__ import annotations

import sizes


def test_the_page_carries_the_table_the_data_renders() -> None:
    page = sizes.PAGE.read_text(encoding="utf-8")
    start = page.index(sizes.OPENS) + len(sizes.OPENS)
    block = page[start : page.index(sizes.CLOSES)].strip()

    assert block == sizes.table(sizes.load()), "run `python sizes.py --write`"


def test_every_size_says_every_figure_the_table_has_a_column_for() -> None:
    wanted = {
        "name",
        "ships",
        "run",
        "backbone",
        "parameters",
        "download_mib",
        "right_at_80",
        "right_at_90",
        "card_mib",
        "people",
    }
    for size in sizes.load()["sizes"]:
        assert wanted <= size.keys(), size.get("name")


LARGE: sizes.Size = {
    "name": "large",
    "ships": True,
    "run": "large-run",
    "backbone": "large/backbone",
    "parameters": 4_022_000_000,
    "download_mib": 8403,
    "right_at_80": 0.8392,
    "right_at_90": None,
    "card_mib": 12851,
    "people": [],
}
MEASURED: sizes.Measured = {"frontier": "f"}


def test_figures_read_the_way_a_person_reads_them() -> None:
    data: sizes.Sizes = {"measured": MEASURED, "sizes": [LARGE]}

    row = sizes.table(data).splitlines()[2]

    assert row == "| large | 4.0B | 8.8 GB | 83.9% | pending |"


def test_a_size_nobody_can_download_is_left_off_the_table() -> None:
    data: sizes.Sizes = {
        "measured": MEASURED,
        "sizes": [{**LARGE, "name": "unpublished", "ships": False}, LARGE],
    }

    rendered = sizes.table(data)

    assert "unpublished" not in rendered
    assert rendered.splitlines()[2].startswith("| large |")


def test_what_each_column_was_measured_on_keeps_to_the_prose_width() -> None:
    said = "word " * 60
    data: sizes.Sizes = {
        "measured": {"frontier": said},
        "sizes": [],
    }

    notes = sizes.table(data).splitlines()[3:]

    assert len(notes) > 1
    assert all(len(line) <= sizes.WIDTH for line in notes)
    assert all(line.startswith(("- **", "  ")) for line in notes)


def test_the_page_block_is_replaced_and_nothing_around_it() -> None:
    text = f"before\n{sizes.OPENS}\nold\n{sizes.CLOSES}\nafter\n"

    assert sizes.in_page(text, "new") == f"before\n{sizes.OPENS}\nnew\n{sizes.CLOSES}\nafter\n"


def test_steams_portuguese_is_named_for_portugal_and_brazilian_for_brazil() -> None:
    names = sizes.language_names()

    assert names["portuguese"][1] == "Portuguese (Portugal)"
    assert names["brazilian"][1] == "Brazilian Portuguese"
