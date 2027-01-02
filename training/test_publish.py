from __future__ import annotations

import json
from typing import TYPE_CHECKING

import pytest

import publish

if TYPE_CHECKING:
    from pathlib import Path

COMMIT = "614241f622f53c4eeff9890bdc4f31cfecc418b3"
HASH = "a" * 64


def test_pinning_a_size_fills_its_repository_commit_tag_hashes_and_lengths_and_nothing_else() -> (
    None
):
    source = publish.READER_RS.read_text(encoding="utf-8")
    files: dict[str, tuple[str, int]] = dict.fromkeys(publish.MODEL_FILES, (HASH, 1234567))
    release = ("someone/game-review-reader-small", COMMIT, "v7")
    pinned = publish.pin_reader(source, "small", "SMALL_FILES", release, files)
    assert publish.pins_in(pinned, "SMALL_FILES") == dict.fromkeys(files, HASH)

    def constant(text: str, name: str) -> str:
        return text.split(f"const {name}")[1].split("];", maxsplit=1)[0]

    assert constant(pinned, "SMALL_FILES").count("bytes: 1_234_567,") == len(files)
    assert constant(pinned, "STANDARD_FILES") == constant(source, "STANDARD_FILES"), (
        "pinning one size must leave the other's files alone"
    )
    small = pinned.split('name: "small"')[1].split('name: "standard"')[0]
    for value in release:
        assert f'"{value}"' in small
    standard = pinned.split('name: "standard"')[1].split("files:")[0]
    assert standard == source.split('name: "standard"')[1].split("files:")[0]


def test_pinning_a_search_model_fills_its_repository_commit_and_tag() -> None:
    source = publish.SEARCH_RS.read_text(encoding="utf-8")
    release = ("someone/steamgauge-search-reranker", COMMIT, "v7")
    pinned = publish.pin_search(source, "RERANKER", release)
    reranker = pinned.split("pub const RERANKER")[1]
    for value in release:
        assert f'"{value}"' in reranker

    def encoder(text: str) -> str:
        return text.split("pub const ENCODER")[1].split("pub const RERANKER", maxsplit=1)[0]

    assert encoder(pinned) == encoder(source), "pinning one model must leave the other alone"


def test_the_search_pins_are_read_from_the_tool_itself() -> None:
    pins = publish.pins_in(publish.SEARCH_RS.read_text(encoding="utf-8"), "ENCODER")
    assert set(pins) == set(publish.SEARCH_FILES)
    assert all(len(digest) == 64 for digest in pins.values())


def test_the_writer_is_pinned_and_read_from_the_tool_itself() -> None:
    source = publish.WRITER_RS.read_text(encoding="utf-8")
    _, repo, constant, base = publish.WRITER
    pins = publish.pins_in(source, constant)
    assert set(pins) == set(publish.WRITER_FILES)
    assert all(len(digest) == 64 for digest in pins.values())
    release = (f"someone/{repo}", COMMIT, "v7")
    writer = publish.pin_search(source, constant, release).split(f"pub const {constant}")[1]
    for value in release:
        assert f'"{value}"' in writer.split("assets:")[0]
    card = publish.writer_card(base)
    assert f"base_model: {base}" in card
    assert "36 layers" in card


def test_only_the_named_fields_are_published() -> None:
    publish.checked([{"review_id": "1", "subject": "bugs"}], publish.LABEL_FIELDS, "labels")
    publish.checked(
        [{"review_id": "1", "text_sha256": "x", "censored": [[13, 4]]}],
        publish.REVIEW_FIELDS,
        "review facts",
    )
    for leak in ("text", "review", "author_steamid", "author", "splitter"):
        with pytest.raises(SystemExit):
            publish.checked([{"review_id": "1", leak: "x"}], publish.LABEL_FIELDS, "labels")
    for fields in (publish.LABEL_FIELDS, publish.JUDGEMENT_FIELDS, publish.REVIEW_FIELDS):
        assert not fields & {"text", "review", "author", "author_steamid", "steamid"}


def test_a_claim_read_again_twice_goes_up_once_from_the_first_reading(tmp_path: Path) -> None:
    game = tmp_path / "7"
    for reading, subject in (("second", "story"), ("opus", "bugs")):
        (game / reading).mkdir(parents=True)
        (game / reading / "labels.json").write_text(
            f'[{{"app_id": 7, "review_id": "r", "index": 0, "start": 0, "end": 5,'
            f' "subject": "{subject}"}}]',
            encoding="utf-8",
        )
    (game / "opus" / "labels.json").write_text(
        '[{"app_id": 7, "review_id": "r", "index": 0, "start": 0, "end": 5, "subject": "bugs"},'
        ' {"app_id": 7, "review_id": "r", "index": 1, "start": 6, "end": 9, "subject": "price"}]',
        encoding="utf-8",
    )
    _, again, _, _ = publish.read_labels(tmp_path)
    assert [(row["index"], row["subject"]) for row in again] == [(0, "story"), (1, "price")]


def test_a_claim_read_again_under_two_indexes_goes_up_once(tmp_path: Path) -> None:
    game = tmp_path / "7"
    for reading, index, subject in (("second", 0, "story"), ("opus", 1, "bugs")):
        (game / reading).mkdir(parents=True)
        (game / reading / "labels.json").write_text(
            f'[{{"app_id": 7, "review_id": "r", "index": {index}, "start": 0, "end": 5,'
            f' "subject": "{subject}"}}]',
            encoding="utf-8",
        )
    _, again, _, _ = publish.read_labels(tmp_path)
    assert [(row["index"], row["subject"]) for row in again] == [(0, "story")]


def test_a_second_label_with_no_span_stops_the_publish_with_a_message(tmp_path: Path) -> None:
    (tmp_path / "7" / "second").mkdir(parents=True)
    (tmp_path / "7" / "second" / "labels.json").write_text(
        '[{"app_id": 7, "review_id": "r", "index": 0, "subject": "story"}]', encoding="utf-8"
    )
    with pytest.raises(SystemExit, match="a row has no start; nothing can be joined back"):
        publish.read_labels(tmp_path)


def test_every_persons_answers_go_up_and_two_answers_to_one_claim_both_do(tmp_path: Path) -> None:
    for person, subject in (("one", "story"), ("two", "bugs")):
        folder = tmp_path / "7" / "gold" / person
        folder.mkdir(parents=True)
        (folder / "labels.json").write_text(
            f'[{{"app_id": 7, "review_id": "r", "index": 0, "subject": "{subject}",'
            f' "produced_by": "{person}"}}]',
            encoding="utf-8",
        )
        (folder / "acceptable.json").write_text(
            f'[{{"review_id": "r", "index": 0, "subject": "price", "acceptable": true,'
            f' "by": "{person}"}}]',
            encoding="utf-8",
        )
    _, _, gold, acceptable = publish.read_labels(tmp_path)
    assert [(row["produced_by"], row["subject"]) for row in gold] == [
        ("one", "story"),
        ("two", "bugs"),
    ]
    assert [(row["app_id"], row["by"]) for row in acceptable] == [(7, "one"), (7, "two")]


def test_the_card_credits_each_person_by_the_name_they_gave_beside_their_handle() -> None:
    agreed: dict[str, float] = {"claims": 0}
    names = {"one": "Ann One", "two": "Bo Two"}
    alone = publish.dataset_card(
        publish.Counts(1, 1), agreed, labelled_by=publish.Credits(gold={"one": 200}, names=names)
    )
    assert "200 claims labelled by one person, Ann One (`one`)." in alone
    card = publish.dataset_card(
        publish.Counts(1, 1),
        agreed,
        labelled_by=publish.Credits(gold={"two": 580, "one": 200}, names=names),
    )
    assert "780 answers from 2 people" in card
    assert "Bo Two (`two`, 580), Ann One (`one`, 200)" in card


def test_the_card_thanks_the_gold_people_and_counts_their_answers_by_language() -> None:
    names = {"one": "Ann One", "two": "Bo Two"}
    gold = [
        {"produced_by": "one", "language": "english"},
        *({"produced_by": "two", "language": "english"} for _ in range(2)),
        {"produced_by": "two", "language": "russian"},
    ]
    card = publish.dataset_card(
        publish.Counts(1, 1),
        {"claims": 0},
        labelled_by=publish.Credits(
            gold={"two": 3, "one": 1}, names=names, answers=publish.answers_table(gold, names)
        ),
    )
    assert "Gold answers by Bo Two (3) and Ann One (1). Thank you." in card
    assert "| Bo Two | 2 | 1 | 3 |" in card
    assert "| Ann One | 1 | 0 | 1 |" in card


def test_a_gold_labeller_with_no_name_to_credit_is_not_published(tmp_path: Path) -> None:
    claim = '"app_id": 7, "review_id": "r", "index": 0, "start": 0, "end": 4, "subject": "bugs"'
    game = tmp_path / "claims" / "7"
    (game / "gold" / "stranger").mkdir(parents=True)
    (game / "labels.json").write_text(
        f'[{{{claim}, "polarity": "praise", "produced_by": "a model"}}]', encoding="utf-8"
    )
    (game / "gold" / "stranger" / "labels.json").write_text(
        f'[{{{claim}, "polarity": "praise", "produced_by": "stranger", "taxonomy": "t"}}]',
        encoding="utf-8",
    )
    facts = tmp_path / "reviews.jsonl"
    facts.write_text('{"app_id": 7, "review_id": "r"}\n', encoding="utf-8")
    people = tmp_path / "people.json"
    people.write_text('{"one": "Ann One"}', encoding="utf-8")
    staging = tmp_path / "staging"
    staging.mkdir()
    with pytest.raises(SystemExit, match="for stranger"):
        publish.stage_dataset(str(game.parent), str(facts), staging, str(people))


def labelled(
    review_id: str, start: int = 0, end: int = 4, index: int = 0, by: str = "a model"
) -> str:
    return (
        f'{{"app_id": 7, "review_id": "{review_id}", "index": {index}, "start": {start},'
        f' "end": {end}, "subject": "bugs", "polarity": "praise", "ambiguous": false,'
        f' "confidence": "high", "produced_by": "{by}"}}'
    )


def stage(
    tmp_path: Path,
    first: list[str],
    facts: list[dict[str, object]],
    second: list[str] | None = None,
) -> tuple[list[tuple[str, Path]], Path]:
    game = tmp_path / "claims" / "7"
    game.mkdir(parents=True)
    (game / "labels.json").write_text(f"[{','.join(first)}]", encoding="utf-8")
    if second:
        (game / "second").mkdir()
        (game / "second" / "labels.json").write_text(f"[{','.join(second)}]", encoding="utf-8")
    facts_file = tmp_path / "review-facts.jsonl"
    # U+2028 is a line break to str.splitlines and not to JSONL.
    texts = {fact["review_id"]: f"text\u2028of {fact['review_id']}" for fact in facts}
    (game / "reviews.jsonl").write_text(
        "".join(json.dumps({"review_id": rid, "text": text}) + "\n" for rid, text in texts.items()),
        encoding="utf-8",
    )
    facts_file.write_text(
        "".join(
            json.dumps(
                {
                    "app_id": 7,
                    "created": 1,
                    "language": "english",
                    "text_sha256": publish.sha256_text(texts[fact["review_id"]]),
                    **fact,
                }
            )
            + "\n"
            for fact in facts
        ),
        encoding="utf-8",
    )
    people = tmp_path / "people.json"
    people.write_text("{}", encoding="utf-8")
    staging = tmp_path / "staging"
    staging.mkdir()
    staged = publish.stage_dataset(str(game.parent), str(facts_file), staging, str(people))
    return staged, staging


def lines_of(path: Path) -> list[dict[str, object]]:
    lines = path.read_text(encoding="utf-8").split("\n")
    return [json.loads(line) for line in lines if line]


def test_labels_on_a_review_with_no_facts_are_left_out_and_counted_on_the_card(
    tmp_path: Path,
) -> None:
    staged, staging = stage(
        tmp_path,
        [labelled("r"), labelled("gone"), labelled("lost")],
        [{"review_id": "r"}],
        second=[labelled("gone", index=1)],
    )

    assert [name for name, _ in staged][-4:-1] == [
        "acceptable.jsonl",
        "review-facts.jsonl",
        "review-text.jsonl",
    ]
    assert len(lines_of(staging / "claims.jsonl")) == 1
    assert lines_of(staging / "second-labels.jsonl") == []
    assert not (staging / "reviews.jsonl").exists()
    card = (staging / f"{publish.DATASET}.md").read_text(encoding="utf-8")
    assert "3 labels on 2 reviews are not published." in card


def test_a_label_whose_bytes_hold_other_words_is_left_out_and_counted(tmp_path: Path) -> None:
    listed = [[0, 4]]
    _, staging = stage(
        tmp_path,
        [labelled("r"), labelled("r", 5, 9, 1), labelled("s")],
        [
            {"review_id": "r", "other_words": listed},
            {"review_id": "s", "other_words": listed},
        ],
    )

    claims = lines_of(staging / "claims.jsonl")
    assert [(row["start"], row["end"]) for row in claims] == [(5, 9)]
    facts = lines_of(staging / "review-facts.jsonl")
    assert [fact["review_id"] for fact in facts] == ["r"]
    assert "other_words" not in facts[0]
    card = (staging / f"{publish.DATASET}.md").read_text(encoding="utf-8")
    assert "2 labels on 2 reviews are not published." in card


def test_a_label_with_more_bytes_than_its_words_goes_up_at_the_words(tmp_path: Path) -> None:
    _, staging = stage(
        tmp_path,
        [labelled("r", 0, 12)],
        [{"review_id": "r", "tidied": [[0, 12, 0, 11]]}],
        second=[labelled("r", 0, 12, index=1)],
    )

    spans = [
        (row["start"], row["end"])
        for name in ("claims.jsonl", "second-labels.jsonl")
        for row in lines_of(staging / name)
    ]
    assert spans == [(0, 11), (0, 11)]
    assert "tidied" not in lines_of(staging / "review-facts.jsonl")[0]


def test_the_censor_runs_of_a_review_go_up_with_its_facts() -> None:
    fact: dict[str, object] = {"review_id": "r", "text_sha256": "x", "censored": [[13, 4]]}

    _, facts, _ = publish.publishable(([labelled_row("r")], [], [], []), [fact])

    assert facts == [fact]


def labelled_row(review_id: str) -> dict[str, object]:
    return {"app_id": 7, "review_id": review_id, "index": 0, "start": 0, "end": 4}


def test_a_gold_answer_and_its_judgement_are_left_out_together() -> None:
    def answer(review_id: str, by: str, start: int = 0, end: int = 4) -> dict[str, object]:
        return {
            "app_id": 7,
            "review_id": review_id,
            "index": 0,
            "start": start,
            "end": end,
            "produced_by": by,
        }

    def judged(review_id: str, by: str) -> dict[str, object]:
        return {"app_id": 7, "review_id": review_id, "index": 0, "by": by, "acceptable": True}

    gold = [answer("r", "one"), answer("r", "two", 5, 9), answer("s", "one")]
    acceptable = [judged("r", "one"), judged("r", "two"), judged("s", "one")]
    facts: list[dict[str, object]] = [
        {"review_id": "r", "other_words": [[0, 4]]},
        {"review_id": "s"},
    ]

    (_, _, kept, judgements), reviews, lost = publish.publishable(([], [], gold, acceptable), facts)

    assert [(row["review_id"], row["produced_by"]) for row in kept] == [("r", "two"), ("s", "one")]
    assert [(row["review_id"], row["by"]) for row in judgements] == [("r", "two"), ("s", "one")]
    assert [row["review_id"] for row in reviews] == ["r", "s"]
    assert [(row["review_id"], row["produced_by"]) for row in lost] == [("r", "one")]


def test_a_publication_with_every_label_left_out_stops(tmp_path: Path) -> None:
    with pytest.raises(SystemExit, match="every label is left out"):
        stage(tmp_path, [labelled("gone")], [{"review_id": "r"}])


def row(
    subject: str,
    polarity: str = "praise",
    *,
    ambiguous: bool = False,
    index: int = 0,
    span: tuple[int, int] | None = None,
) -> dict[str, object]:
    start, end = span or (index * 10, index * 10 + 5)
    return {
        "app_id": 1,
        "review_id": "r",
        "index": index,
        "start": start,
        "end": end,
        "subject": subject,
        "polarity": polarity,
        "ambiguous": ambiguous,
    }


def test_kappa_is_zero_at_chance_and_one_at_perfect_agreement() -> None:
    assert publish.kappa([("a", "a"), ("b", "b")]) == 1.0
    assert publish.kappa([("a", "b"), ("b", "a")]) < 0
    assert publish.kappa([]) == 0.0


def test_agreement_joins_on_the_claim_and_ignores_claims_read_once() -> None:
    first = [row("verdict", index=0), row("gameplay", "complaint", index=1), row("story", index=2)]
    again = [row("verdict", index=0), row("story", "complaint", index=1)]
    found = publish.agreement(first, again)
    assert found["claims"] == 2
    assert found["subject"] == 0.5
    assert found["polarity"] == 1.0


def test_agreement_pairs_a_second_label_with_the_first_label_of_the_same_bytes() -> None:
    first = [
        row("story", span=(0, 5)),
        row("bugs", "complaint", span=(6, 9)),
    ]
    again = [row("story", span=(0, 5))]
    found = publish.agreement(first, again)
    assert found["claims"] == 1
    assert found["subject"] == 1.0
    assert found["polarity"] == 1.0


def test_the_card_carries_what_the_rows_say() -> None:
    card = publish.dataset_card(
        publish.Counts(10, 2, 3),
        {
            "claims": 4,
            "subject": 0.75,
            "subject_kappa": 0.7,
            "polarity": 1.0,
            "polarity_kappa": 1.0,
            "ambiguous": 0.5,
            "contested_kappa": 0.4,
        },
        labelled_by=publish.Credits(labellers={"model-a": 7, "model-b": 3}),
    )
    assert "10 claims from 3 Steam reviews of 2 games" in card
    assert "`review-text.jsonl`" in card
    assert "fetch_text" not in card
    assert "are not published" not in card
    assert "4 claims have a second label" in card
    assert "| `subject` | 75% | 0.70 |" in card
    assert "| `ambiguous` | 50% | 0.40 |" in card
    assert "model-a (7), model-b (3)" in card
    assert "`splitter`" not in card


def test_each_published_review_goes_up_with_its_kept_text_and_nothing_of_its_author(
    tmp_path: Path,
) -> None:
    _, staging = stage(tmp_path, [labelled("r"), labelled("lost")], [{"review_id": "r"}])

    assert lines_of(staging / "review-text.jsonl") == [
        {"app_id": 7, "review_id": "r", "language": "english", "text": "text\u2028of r"}
    ]


def test_a_review_whose_kept_text_does_not_match_its_fingerprint_stops_the_publish(
    tmp_path: Path,
) -> None:
    with pytest.raises(SystemExit, match="review r has no kept text that matches"):
        stage(tmp_path, [labelled("r")], [{"review_id": "r", "text_sha256": HASH}])


def test_a_dataset_is_filed_by_how_many_claims_it_holds() -> None:
    assert publish.size_category(48_788) == "10K<n<100K"
    assert publish.size_category(999) == "n<1K"


def test_the_card_names_the_configs_languages_and_held_out_games() -> None:
    card = publish.dataset_card(
        publish.Counts(10, 2, 3, languages=("en", "ru"), held_out=(7, 9)),
        {"claims": 0},
    )
    assert "- config_name: gold" in card
    assert "- ru" in card
    assert "Steam app ids: 7, 9." in card
    assert "open an issue" in card


def test_a_claim_two_draws_handed_out_goes_up_once_as_the_training_export_reads_it(
    tmp_path: Path,
) -> None:
    game = tmp_path / "7"
    for folder, start, subject in (
        ("", 0, "story"),
        ("keyword", 0, "bugs"),
        ("retrieved", 6, "bugs"),
        ("multilingual", 6, "price"),
    ):
        (game / folder).mkdir(parents=True, exist_ok=True)
        (game / folder / "labels.json").write_text(
            f"[{labelled('r', start, start + 4).replace('bugs', subject)}]", encoding="utf-8"
        )

    read = publish.read_labels(tmp_path)
    (rows, _, _, _), _, _ = publish.publishable(read, [{"review_id": "r"}])

    assert [(row["start"], row["subject"]) for row in rows] == [(0, "story"), (6, "price")]


def test_a_label_the_splitter_no_longer_cuts_is_published_beside_one_of_its_index(
    tmp_path: Path,
) -> None:
    _, staging = stage(
        tmp_path,
        [labelled("r", 0, 9), labelled("r", 0, 4)],
        [{"review_id": "r", "recut": [[0, 9]]}],
        second=[labelled("r", 0, 9)],
    )

    claims = lines_of(staging / "claims.jsonl")
    assert [(row["index"], row["start"], row["end"]) for row in claims] == [(0, 0, 9), (0, 0, 4)]
    assert len(lines_of(staging / "second-labels.jsonl")) == 1
    assert "recut" not in lines_of(staging / "review-facts.jsonl")[0]
    card = (staging / f"{publish.DATASET}.md").read_text(encoding="utf-8")
    assert "are not published" not in card


def test_a_judgement_that_could_belong_to_two_gold_answers_stops_the_publish() -> None:
    gold = [labelled_row("r"), {**labelled_row("r"), "start": 5, "end": 9}]
    judged: list[dict[str, object]] = [{"app_id": 7, "review_id": "r", "index": 0}]

    with pytest.raises(SystemExit, match="more than one gold answer"):
        publish.publishable(([], [], gold, judged), [{"review_id": "r"}])


def test_two_labels_that_land_on_the_same_words_are_one_row(tmp_path: Path) -> None:
    _, staging = stage(
        tmp_path,
        [labelled("r", 0, 11), labelled("r", 0, 12, index=1)],
        [{"review_id": "r", "tidied": [[0, 12, 0, 11]]}],
    )

    assert [(row["index"], row["end"]) for row in lines_of(staging / "claims.jsonl")] == [(0, 11)]


def test_a_claim_that_repeats_stops_the_publish(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(publish, "once", list)

    with pytest.raises(SystemExit, match="more than one label"):
        stage(tmp_path, [labelled("r"), labelled("r", index=1)], [{"review_id": "r"}])


def test_every_reference_label_names_the_draw_it_sits_in() -> None:
    reference = publish.REPO / "reference" / "claims"
    wrong = [
        f"{path.relative_to(reference)}: {row['subset']}"
        for draw in ("", *publish.TEACHING_SETS)
        for path in reference.glob(f"*/{draw}/labels.json")
        for row in json.loads(path.read_text(encoding="utf-8"))
        if row["subset"] != (draw or "random")
    ]
    assert not wrong, f"{len(wrong)} labels, such as {wrong[:3]}"
