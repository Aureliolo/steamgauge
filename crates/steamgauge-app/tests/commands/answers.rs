//! The commands that take a labeller's answers back, score them or export them: `ingest-claims`,
//! `ingest-revisit`, `ingest-gold`, `ingest-induced`, `measure-claims`, `compare-labels`,
//! `ceiling`, `export-training` and `export-review-facts`.

use std::path::Path;

use serde_json::{Value, json};
use steamgauge_stand_ins::tempdir::Dir;

use crate::ran;
use crate::tiny::{HELD_OUT, TRAINED, labelled};

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn has_line(out: &str, line: &str) -> bool {
    out.lines().any(|found| found == line)
}

/// Whether a line holds exactly these fields, whatever the padding between them.
fn has_fields(out: &str, fields: &[&str]) -> bool {
    out.lines()
        .any(|line| line.split_whitespace().eq(fields.iter().copied()))
}

/// The JSON array a command wrote.
fn array(path: &Path) -> Vec<Value> {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// The lines of a JSONL file, each parsed.
fn rows(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// One returned label for the only claim of a review, in the form a labeller writes it.
fn returned(review: &str, subject: &str, polarity: &str) -> Value {
    json!({
        "review_id": review,
        "index": 0,
        "subject": subject,
        "polarity": polarity,
        "ironic": false,
        "confidence": "high",
        "ambiguous": false,
    })
}

/// Writes `answers` as the one file of a folder of returned labels.
fn returned_folder(parent: &Path, name: &str, answers: &[Value]) -> std::path::PathBuf {
    let folder = parent.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("answers.json"),
        serde_json::to_vec(answers).unwrap(),
    )
    .unwrap();
    folder
}

/// The subject a label file holds for a review.
fn subject_of(labels: &[Value], review: &str) -> String {
    labels
        .iter()
        .find(|label| label["review_id"] == review)
        .unwrap()["subject"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn ingest_claims_files_what_came_back_under_its_labeller() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let set = reference.join(TRAINED.to_string());
    std::fs::remove_file(set.join("labels.json")).unwrap();
    let from = returned_folder(
        dir.path(),
        "returned",
        &[
            returned("501", "bugs", "complaint"),
            {
                let mut unsure = returned("502", "graphics", "praise");
                unsure["ambiguous"] = json!(true);
                unsure
            },
            {
                let mut miscut = returned("503", "bugs", "complaint");
                miscut["split_wrong"] = json!(true);
                miscut
            },
            returned("504", "verdict", "neutral"),
        ],
    );

    let done = ran(
        dir.path(),
        &[
            "ingest-claims",
            "5",
            "--from",
            text(&from),
            "--by",
            " ",
            "--to",
            text(&set),
        ],
    );
    assert_ne!(done.code, 0, "{}", done.out);
    assert!(done.err.contains("cannot be empty"), "{}", done.err);
    assert!(!set.join("labels.json").exists());

    let done = ran(
        dir.path(),
        &[
            "ingest-claims",
            "5",
            "--from",
            text(&from),
            "--by",
            "a-model",
            "--to",
            text(&set),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    for line in [
        "accepted     4 claims",
        "contested    1",
        "mis-split    1",
        "polarity     praise 1, complaint 2, neutral 1",
        "commonest    bugs 2, graphics 1, verdict 1",
    ] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }

    let filed = array(&set.join("labels.json"));
    assert_eq!(filed.len(), 4);
    for label in &filed {
        assert_eq!(label["produced_by"], "a-model");
        assert_eq!(label["taxonomy"], steamgauge_core::taxonomy::sheet());
    }
    assert!(!done.out.contains("not clean"), "{}", done.out);
    assert!(!done.out.contains("kept "), "{}", done.out);

    // Answers for one review leave the labels the set already holds for the rest.
    let again = returned_folder(dir.path(), "again", &[returned("501", "bugs", "complaint")]);
    let done = ran(
        dir.path(),
        &[
            "ingest-claims",
            "5",
            "--from",
            text(&again),
            "--by",
            "a-model",
            "--to",
            text(&set),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let line = "kept         3 labels already in the set, for claims these files do not answer";
    assert!(has_line(&done.out, line), "{line}\n{}", done.out);
}

#[test]
fn ingest_claims_says_what_the_returned_files_leave_out_or_cannot_place() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let set = reference.join(TRAINED.to_string());
    std::fs::remove_file(set.join("labels.json")).unwrap();
    let from = returned_folder(
        dir.path(),
        "returned",
        &[
            returned("501", "bugs", "complaint"),
            returned("502", "not-a-subject", "praise"),
            returned("9999", "bugs", "complaint"),
        ],
    );

    let done = ran(
        dir.path(),
        &[
            "ingest-claims",
            "5",
            "--from",
            text(&from),
            "--by",
            "a-model",
            "--to",
            text(&set),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    for line in [
        "not clean:",
        "  3 claims drawn but never labelled",
        "  1 labels naming a claim nobody drew",
        "  1 labels the sheet does not offer",
    ] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }
}

#[test]
fn ingest_revisit_replaces_only_what_was_asked() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let set = reference.join(TRAINED.to_string());
    let done = ran(
        dir.path(),
        &[
            "revisit",
            "5",
            "--words",
            "crashes",
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let from = returned_folder(
        dir.path(),
        "answers",
        &[
            returned("501", "performance", "complaint"),
            returned("503", "bugs", "complaint"),
        ],
    );

    let done = ran(
        dir.path(),
        &[
            "ingest-revisit",
            "5",
            "--from",
            text(&from),
            "--by",
            "a-model",
            "--to",
            text(&set),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    for line in [
        "revisited  2 claims",
        "moved      1 of them to another subject",
    ] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }

    let filed = array(&set.join("labels.json"));
    assert_eq!(filed.len(), 4);
    for (review, subject) in [
        ("501", "performance"),
        ("503", "bugs"),
        ("502", "graphics"),
        ("504", "verdict"),
    ] {
        assert_eq!(subject_of(&filed, review), subject, "{review}");
    }
    assert!(
        !done.out.contains("unknown") && !done.out.contains("rejected"),
        "{}",
        done.out
    );
}

#[test]
fn ingest_revisit_names_the_answers_it_cannot_place() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let set = reference.join(TRAINED.to_string());
    let from = returned_folder(
        dir.path(),
        "answers",
        &[
            returned("501", "performance", "complaint"),
            returned("9999", "bugs", "complaint"),
            returned("503", "not-a-subject", "complaint"),
        ],
    );

    let done = ran(
        dir.path(),
        &[
            "ingest-revisit",
            "5",
            "--from",
            text(&from),
            "--by",
            "a-model",
            "--to",
            text(&set),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    for line in [
        "revisited  1 claims",
        "unknown    1 claims",
        "  9999#0",
        "rejected    1 claims",
    ] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }
}

#[test]
fn ingest_gold_files_a_persons_answer_through_the_program() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let answers = dir.path().join("answers.json");
    std::fs::write(
        &answers,
        serde_json::to_vec(&[json!({
            "app_id": HELD_OUT,
            "review_id": "2701",
            "index": 0,
            "subject": "bugs",
            "polarity": "complaint",
            "sheet": steamgauge_core::taxonomy::sheet(),
            "by": "one",
        })])
        .unwrap(),
    )
    .unwrap();

    let done = ran(
        dir.path(),
        &[
            "ingest-gold",
            "--from",
            text(&answers),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(
        has_fields(
            &done.out,
            &["27", "1", "adjudicated,", "1", "held", "for", "one"]
        ),
        "{}",
        done.out
    );
    for line in [
        "gold       1 claims by one",
        "agreement  1 of them (100.0%) match the labeller already on record",
    ] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }

    let set = reference.join(HELD_OUT.to_string());
    let filed = array(&steamgauge_core::gold::answers_of(&set, "one").join("labels.json"));
    assert_eq!(filed.len(), 1);
    assert_eq!(filed[0]["review_id"], "2701");
    assert_eq!(filed[0]["produced_by"], "one");
    assert_eq!(filed[0]["subject"], "bugs");
    assert!(!done.out.contains("answers name a claim"), "{}", done.out);
}

#[test]
fn ingest_gold_leaves_a_half_answered_claim_for_the_page_to_ask_again() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let answer = |subject: &str, polarity: &str| {
        json!({
            "app_id": HELD_OUT,
            "review_id": "2701",
            "index": 0,
            "subject": subject,
            "polarity": polarity,
            "sheet": steamgauge_core::taxonomy::sheet(),
            "by": "one",
        })
    };
    let answers = dir.path().join("answers.json");
    std::fs::write(
        &answers,
        serde_json::to_vec(&[
            answer("bugs", "complaint"),
            answer("bugs", ""),
            answer("", "praise"),
        ])
        .unwrap(),
    )
    .unwrap();

    let done = ran(
        dir.path(),
        &[
            "ingest-gold",
            "--from",
            text(&answers),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    for line in [
        "unfinished 2 answers have a subject or a polarity but not both; the page still asks them",
        "gold       1 claims by one",
    ] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }
    assert!(!done.out.contains("answers name a claim"), "{}", done.out);
    assert!(!done.out.contains("rejudged"), "{}", done.out);
}

#[test]
fn ingest_gold_says_how_many_answers_were_given_again_and_what_share_match() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let answers = dir.path().join("answers.json");
    let answer = |review: &str, subject: &str, rejudged: bool| {
        json!({
            "app_id": HELD_OUT,
            "review_id": review,
            "index": 0,
            "subject": subject,
            "polarity": "complaint",
            "sheet": steamgauge_core::taxonomy::sheet(),
            "by": "one",
            "rejudged": rejudged,
        })
    };
    std::fs::write(
        &answers,
        serde_json::to_vec(&[answer("2701", "bugs", true), answer("2702", "audio", false)])
            .unwrap(),
    )
    .unwrap();

    let done = ran(
        dir.path(),
        &[
            "ingest-gold",
            "--from",
            text(&answers),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    for line in [
        "gold       2 claims by one",
        "rejudged   1 of them were answered again with the labellers' answers and the sheet's rule in view, and that answer is the one filed",
        "agreement  1 of them (50.0%) match the labeller already on record",
    ] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }
}

/// The one answer on a claim of the held-out game that these tests file.
fn answer_on_2701() -> Value {
    json!({
        "app_id": HELD_OUT,
        "review_id": "2701",
        "index": 0,
        "subject": "bugs",
        "polarity": "complaint",
        "sheet": steamgauge_core::taxonomy::sheet(),
        "by": "one",
    })
}

#[test]
fn ingest_gold_refuses_an_answer_on_a_template_option_its_author_left_blank() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let sample = reference.join(HELD_OUT.to_string()).join("sample.json");
    let mut drawn = array(&sample);
    drawn[0]["claims"][0]["text"] = json!(".");
    std::fs::write(&sample, serde_json::to_vec(&drawn).unwrap()).unwrap();
    let answers = dir.path().join("answers.json");
    std::fs::write(&answers, serde_json::to_vec(&[answer_on_2701()]).unwrap()).unwrap();

    let done = ran(
        dir.path(),
        &[
            "ingest-gold",
            "--from",
            text(&answers),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let line = "       27  1 answers are on a template option its author left blank, refused";
    assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    assert!(
        has_line(&done.out, "gold       0 claims by one"),
        "{}",
        done.out
    );
    assert_eq!(
        array(&answers).len(),
        0,
        "the answer nothing will score is removed"
    );
}

#[test]
fn ingest_gold_refuses_an_answer_on_a_span_this_build_no_longer_cuts() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let labels = reference.join(HELD_OUT.to_string()).join("labels.json");
    let mut rows = array(&labels);
    let start = rows[0]["start"].as_u64().unwrap();
    rows[0]["start"] = json!(start + 1);
    std::fs::write(&labels, serde_json::to_vec(&rows).unwrap()).unwrap();
    let answers = dir.path().join("answers.json");
    std::fs::write(&answers, serde_json::to_vec(&[answer_on_2701()]).unwrap()).unwrap();

    let done = ran(
        dir.path(),
        &[
            "ingest-gold",
            "--from",
            text(&answers),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let line = "       27  1 answers name a span this build does not cut a claim at, refused";
    assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    assert_eq!(
        array(&answers).len(),
        0,
        "the answer nothing will score is removed"
    );
}

#[test]
fn ingest_gold_says_which_answers_name_a_claim_the_set_does_not_have() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let answer = |review: &str| {
        json!({
            "app_id": HELD_OUT,
            "review_id": review,
            "index": 0,
            "subject": "bugs",
            "polarity": "complaint",
            "sheet": steamgauge_core::taxonomy::sheet(),
            "by": "one",
        })
    };
    let answers = dir.path().join("answers.json");
    std::fs::write(
        &answers,
        serde_json::to_vec(&[answer("2701"), answer("9998")]).unwrap(),
    )
    .unwrap();

    let done = ran(
        dir.path(),
        &[
            "ingest-gold",
            "--from",
            text(&answers),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    for line in [
        "       27  1 answers name a claim this set does not have",
        "gold       1 claims by one",
    ] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }
    let left: Vec<Value> = array(&answers);
    assert_eq!(left.len(), 1, "the answer nothing will score is removed");
    assert_eq!(left[0]["review_id"], "2701");
}

#[test]
fn ingest_gold_files_whether_the_readers_other_subject_would_do() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let judgement = |review: &str, offered: &str, acceptable: bool| {
        json!({
            "app_id": HELD_OUT,
            "review_id": review,
            "index": 0,
            "offered": offered,
            "acceptable": acceptable,
            "sheet": steamgauge_core::taxonomy::sheet(),
            "by": "one",
        })
    };
    let answers = dir.path().join("answers.json");
    std::fs::write(
        &answers,
        serde_json::to_vec(&[
            judgement("2701", "performance", true),
            judgement("2702", "audio", false),
            judgement("2702", "graphics", true),
        ])
        .unwrap(),
    )
    .unwrap();

    let done = ran(
        dir.path(),
        &[
            "ingest-gold",
            "--from",
            text(&answers),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let line = "acceptable 2 of the reader's other subjects would also do and 1 would not, \
                filed beside the gold labels by one; the labels are unchanged";
    assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    let set = reference.join(HELD_OUT.to_string());
    let kept = steamgauge_core::gold::acceptable_in(&set, "one");
    assert_eq!(kept.len(), 3);
}

#[test]
fn ingest_induced_keeps_a_subject_three_reviews_support() {
    let dir = Dir::new();
    let handout: Vec<steamgauge_core::diverse::Handout> = ["501", "502", "503", "504"]
        .iter()
        .map(|id| steamgauge_core::diverse::Handout {
            review_id: (*id).to_owned(),
            language: "english".to_owned(),
            novelty: 0.5,
            review: format!("review {id}"),
        })
        .collect();
    let handout_file = dir.path().join("handout.json");
    std::fs::write(&handout_file, serde_json::to_vec(&handout).unwrap()).unwrap();
    let subject = |id: &str, evidence: &[&str]| {
        json!({
            "id": id,
            "label": id,
            "description": "a subject the sheet has no row for",
            "evidence": evidence,
        })
    };
    let returned_file = dir.path().join("returned.json");
    std::fs::write(
        &returned_file,
        serde_json::to_vec(&json!({
            "induced_by": "a-model",
            "subjects": [
                subject("modding", &["501", "502", "503"]),
                subject("two-only", &["501", "502"]),
                subject("stranger", &["501", "502", "503", "9999"]),
            ],
        }))
        .unwrap(),
    )
    .unwrap();
    let kept = dir.path().join("induced").join("5.json");

    let done = ran(
        dir.path(),
        &[
            "ingest-induced",
            "5",
            "--from",
            text(&returned_file),
            "--handout",
            text(&handout_file),
            "--to",
            text(&kept),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    for line in ["handout      4 reviews", "kept         1 of 3 subjects"] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }
    let (_, refused) = done.out.split_once("\nrefused\n").unwrap();
    assert!(refused.contains("two-only"), "{}", done.out);
    assert!(
        refused.lines().any(|line| line.contains("stranger")
            && line.contains("1 of its evidence names reviews not in the handout")),
        "{}",
        done.out
    );
    assert!(!refused.contains("modding"), "{}", done.out);

    let filed: Value = serde_json::from_slice(&std::fs::read(&kept).unwrap()).unwrap();
    assert_eq!(filed["handout_size"], 4);
    assert_eq!(filed["seed"], 1);
    let subjects = filed["subjects"].as_array().unwrap();
    assert_eq!(subjects.len(), 1);
    assert_eq!(subjects[0]["id"], "modding");
}

#[test]
fn ingest_induced_says_where_a_handout_is_missing_and_where_it_cannot_be_read() {
    let dir = Dir::new();
    let from = dir.path().join("returned.json");
    std::fs::write(&from, b"{}").unwrap();
    let missing = dir.path().join("no-handout.json");
    let done = ran(
        dir.path(),
        &[
            "ingest-induced",
            "5",
            "--from",
            text(&from),
            "--handout",
            text(&missing),
        ],
    );
    assert_ne!(done.code, 0, "{}", done.out);
    assert!(
        done.err
            .contains(&format!("no handout at {}", missing.display())),
        "{}",
        done.err
    );
    assert!(done.err.contains("steamgauge distinct 5"), "{}", done.err);

    // A folder where the handout should be exists and cannot be read, which is not the same
    // as there being none.
    let folder = dir.path().join("a-folder");
    std::fs::create_dir(&folder).unwrap();
    let done = ran(
        dir.path(),
        &[
            "ingest-induced",
            "5",
            "--from",
            text(&from),
            "--handout",
            text(&folder),
        ],
    );
    assert_ne!(done.code, 0, "{}", done.out);
    assert!(
        done.err
            .contains(&format!("{} cannot be read", folder.display())),
        "{}",
        done.err
    );
    assert!(!done.err.contains("no handout at"), "{}", done.err);
}

#[test]
fn compare_labels_counts_where_two_readings_differ() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let done = ran(
        dir.path(),
        &["compare-labels", "5", "--reference", text(&reference)],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    for line in ["app 5", "  4 claims read twice, 0 only once"] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }
    assert!(
        done.out.lines().any(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            fields.first() == Some(&"subject")
                && fields.contains(&"75.0%")
                && fields.contains(&"verdict")
                && fields.contains(&"offtopic")
        }),
        "{}",
        done.out
    );
    assert!(!done.out.contains("pooled over every set"), "{}", done.out);
}

/// Marks the first `count` labels in a file as written in Russian.
fn mark_russian(path: &Path, count: usize) {
    let mut rows = array(path);
    for row in rows.iter_mut().take(count) {
        row["language"] = json!("russian");
    }
    std::fs::write(path, serde_json::to_vec(&rows).unwrap()).unwrap();
}

#[test]
fn compare_labels_counts_one_language_with_language() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    for name in ["labels.json", "second/labels.json"] {
        mark_russian(&reference.join("5").join(name), 3);
    }
    let done = ran(
        dir.path(),
        &[
            "compare-labels",
            "5",
            "--reference",
            text(&reference),
            "--language",
            "russian",
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let line = "  3 claims read twice, 0 only once";
    assert!(has_line(&done.out, line), "{line}\n{}", done.out);
}

#[test]
fn compare_labels_pools_the_games_it_is_given() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let done = ran(
        dir.path(),
        &["compare-labels", "5", "27", "--reference", text(&reference)],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let line = "pooled over every set, 6 claims read twice";
    assert!(has_line(&done.out, line), "{line}\n{}", done.out);
}

#[test]
fn measure_claims_scores_what_the_reader_answered() {
    let dir = Dir::new();
    let (library, reference) = labelled(dir.path());
    let done = ran(
        dir.path(),
        &[
            "measure-claims",
            "5",
            "--out",
            text(&library),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    for line in [
        "  4 labelled claims found in the readings, 3 answered, 1 declined (25.0%)",
        "  100.0% of polarity",
    ] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }
    assert!(
        done.out
            .lines()
            .any(|line| line.starts_with("  100.0% agreement on what it answered")),
        "{}",
        done.out
    );
    assert!(
        done.out.contains("These are AGREEMENT figures"),
        "{}",
        done.out
    );
    assert!(!done.out.contains("pooled over"), "{}", done.out);
    assert!(!done.out.contains("have no claim holding"), "{}", done.out);
    let split = "  split by how the labeller called it: 100.0% on 3 clear-cut, - on 0 contested";
    assert!(has_line(&done.out, split), "{split}\n{}", done.out);

    // Only the subjects somebody labelled get a row, the best read first.
    let rows = done
        .out
        .lines()
        .skip_while(|line| !line.trim_start().starts_with("subject"))
        .skip(1)
        .take_while(|line| !line.trim().is_empty())
        .count();
    assert_eq!(rows, 3, "bugs, graphics and the verdict: {}", done.out);
}

#[test]
fn measure_claims_says_how_many_labelled_claims_no_reading_corresponds_to() {
    let dir = Dir::new();
    let (library, reference) = labelled(dir.path());
    let labels = reference.join("5").join("labels.json");
    let mut rows = array(&labels);
    let mut stray = rows[0].clone();
    stray["review_id"] = json!("not-in-this-download");
    rows.push(stray);
    std::fs::write(&labels, serde_json::to_vec(&rows).unwrap()).unwrap();

    let done = ran(
        dir.path(),
        &[
            "measure-claims",
            "5",
            "--out",
            text(&library),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let line = "  1 labelled claims have no claim holding their words in this download (cut \
                differently by this build, edited or removed), so no reading corresponds to them";
    assert!(has_line(&done.out, line), "{line}\n{}", done.out);
}

#[test]
fn measure_claims_scores_one_language_with_language() {
    let dir = Dir::new();
    let (library, reference) = labelled(dir.path());
    let gold = reference.join("5").join("gold").join("someone");
    std::fs::create_dir_all(&gold).unwrap();
    std::fs::copy(
        reference.join("5").join("labels.json"),
        gold.join("labels.json"),
    )
    .unwrap();
    mark_russian(&gold.join("labels.json"), 1);
    let done = ran(
        dir.path(),
        &[
            "measure-claims",
            "5",
            "--out",
            text(&library),
            "--reference",
            text(&reference),
            "--labels",
            "gold/someone",
            "--language",
            "english",
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(
        done.out
            .contains("  3 labelled claims found in the readings"),
        "{}",
        done.out
    );
}

#[test]
fn measure_claims_pools_the_games_it_is_given() {
    let dir = Dir::new();
    let (library, reference) = labelled(dir.path());
    let done = ran(
        dir.path(),
        &[
            "measure-claims",
            "5",
            "27",
            "--out",
            text(&library),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let line = "pooled over 2 games: 6 labelled claims, 5 answered (83.3%), 100.0% agreement, \
                macro F1 0.667";
    assert!(has_line(&done.out, line), "{line}\n{}", done.out);
}

#[test]
fn ceiling_scores_a_trained_game_apart() {
    let dir = Dir::new();
    let (library, reference) = labelled(dir.path());
    let done = ran(
        dir.path(),
        &[
            "ceiling",
            "5",
            "--out",
            text(&library),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let role = steamgauge_core::measure::Role::Train.as_str();
    assert!(
        has_fields(
            &done.out,
            &["5", role, "3", "100.0%", "100.0%", "-", "of", "0"]
        ),
        "{}",
        done.out
    );
    let block = "1 games the model trained on, 3 claims read twice and answered";
    assert!(has_line(&done.out, block), "{block}\n{}", done.out);
    assert!(!done.out.contains("never saw"), "{}", done.out);
}

#[test]
fn export_training_writes_every_labelled_claim() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let to = dir.path().join("training").join("claims.jsonl");
    let done = ran(
        dir.path(),
        &[
            "export-training",
            "--from",
            text(&reference),
            "--to",
            text(&to),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let line = format!("6 labelled claims -> {}", to.display());
    assert!(has_line(&done.out, &line), "{line}\n{}", done.out);
    let written = rows(&to);
    assert_eq!(written.len(), 6);
    let of_held_out = written
        .iter()
        .filter(|row| row["app_id"] == HELD_OUT)
        .count();
    assert_eq!(of_held_out, 2);
    assert!(
        written.iter().all(|row| row["headset_only"] == false),
        "each row carries its set's store facts"
    );
}

/// Hands review `id` of game `app_id` out as other words than its kept text holds at its label.
fn hand_out_other_words(reference: &Path, app_id: u32, id: &str) {
    let sample = reference.join(app_id.to_string()).join("sample.json");
    let mut drawn: Vec<Value> = array(&sample);
    for review in &mut drawn {
        if review["id"] == id {
            review["claims"][0]["text"] = json!("Nothing the review says.");
        }
    }
    std::fs::write(&sample, serde_json::to_vec(&drawn).unwrap()).unwrap();
}

#[test]
fn export_training_counts_a_label_whose_words_are_not_at_its_bytes() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let to = dir.path().join("training").join("claims.jsonl");
    let export = || {
        ran(
            dir.path(),
            &[
                "export-training",
                "--from",
                text(&reference),
                "--to",
                text(&to),
            ],
        )
    };
    let clean = export();
    assert_eq!(clean.code, 0, "{}", clean.err);
    assert!(
        !clean.out.contains("does not hold their words"),
        "{}",
        clean.out
    );

    hand_out_other_words(&reference, TRAINED, "501");
    let done = export();
    assert_eq!(done.code, 0, "{}", done.err);
    let written = format!("5 labelled claims -> {}", to.display());
    let held = "1 rows held back because the kept review does not hold their words at the bytes \
                the label names: the review was edited after its draw, or the set was drawn \
                again under another cut";
    for line in [written.as_str(), held] {
        assert!(has_line(&done.out, line), "{line}\n{}", done.out);
    }
    assert!(rows(&to).iter().all(|row| row["review_id"] != "501"));
}

#[test]
fn ingest_gold_files_an_answer_on_the_words_the_page_showed() {
    let dir = Dir::new();
    let (_, reference) = labelled(dir.path());
    let answers = dir.path().join("answers.json");
    std::fs::write(
        &answers,
        serde_json::to_vec(&[json!({
            "app_id": HELD_OUT,
            "review_id": "2701",
            "index": 0,
            "subject": "bugs",
            "polarity": "complaint",
            "sheet": steamgauge_core::taxonomy::sheet(),
            "by": "one",
        })])
        .unwrap(),
    )
    .unwrap();

    // The page shows the kept text at the label's bytes, so the answer is about those words
    // even where the labeller was handed others.
    hand_out_other_words(&reference, HELD_OUT, "2701");
    let done = ran(
        dir.path(),
        &[
            "ingest-gold",
            "--from",
            text(&answers),
            "--reference",
            text(&reference),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(!done.out.contains("answers name a claim"), "{}", done.out);
    assert!(
        has_fields(
            &done.out,
            &["27", "1", "adjudicated,", "1", "held", "for", "one"]
        ),
        "{}",
        done.out
    );
    assert_eq!(array(&answers).len(), 1, "the answer left its file");
}

#[test]
fn export_review_facts_writes_the_labelled_reviews_alone() {
    let dir = Dir::new();
    let (library, reference) = labelled(dir.path());
    let to = dir.path().join("facts.jsonl");
    let done = ran(
        dir.path(),
        &[
            "export-review-facts",
            "--from",
            text(&reference),
            "--out",
            text(&library),
            "--to",
            text(&to),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let line = format!("6 labelled reviews -> {}", to.display());
    assert!(has_line(&done.out, &line), "{line}\n{}", done.out);
    let written = rows(&to);
    assert_eq!(written.len(), 6);
    assert_eq!(written[0]["app_id"], TRAINED);
    assert_eq!(written[0]["review_id"], "501");
    assert_eq!(
        (&written[0]["censored"], &written[0]["other_words"]),
        (&json!([]), &json!([])),
        "a review kept as drawn has no marks and no label on other words"
    );
    assert!(
        !written
            .iter()
            .any(|row| row["app_id"] == TRAINED && row["review_id"] == "505"),
        "505 names no label"
    );
    assert!(
        !done.out.contains("are not in this machine's captures"),
        "{}",
        done.out
    );
}

#[test]
fn export_review_facts_leaves_out_a_review_with_no_kept_text_and_says_so() {
    let dir = Dir::new();
    let (library, reference) = labelled(dir.path());
    let kept = reference
        .join(TRAINED.to_string())
        .join(steamgauge_core::claimset::REVIEWS);
    let all = std::fs::read_to_string(&kept).unwrap();
    let without: Vec<&str> = all
        .lines()
        .filter(|line| !line.contains("\"503\""))
        .collect();
    std::fs::write(&kept, format!("{}\n", without.join("\n"))).unwrap();
    let to = dir.path().join("facts.jsonl");
    let done = ran(
        dir.path(),
        &[
            "export-review-facts",
            "--from",
            text(&reference),
            "--out",
            text(&library),
            "--to",
            text(&to),
        ],
    );
    assert_eq!(done.code, 0, "{}", done.err);
    let line = format!("5 labelled reviews -> {}", to.display());
    assert!(has_line(&done.out, &line), "{line}\n{}", done.out);
    assert!(
        done.out.contains(
            "\n1 labelled reviews are not in this machine's captures or have no kept text"
        ),
        "{}",
        done.out
    );
    assert!(!rows(&to).iter().any(|row| row["review_id"] == "503"));
}
