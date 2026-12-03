//! Samples a corpus for reviews that each say something the others do not.
//!
//! Farthest-point traversal over a bounded pool of candidates drawn by hash, so the same corpus and
//! seed give the same draw. The exact traversal is quadratic in the corpus, which is too slow for a
//! million reviews.

use std::path::Path;

use crate::{Result, bounded::Smallest};

/// Sized so a subject raised by one review in a thousand still has a few candidates, and the
/// traversal stays at seconds.
const POOL: usize = 4_096;

#[derive(Debug, Clone)]
pub struct Distinct {
    pub text_hash: String,
    /// One minus the cosine to the nearest chosen neighbour. The first pick has none and is 1.
    pub novelty: f32,
}

/// Returns the picks in the order chosen. Novelty never rises after the first pick, which has none.
///
/// # Errors
///
/// Fails if the embeddings are missing or malformed.
pub fn draw(out_dir: &Path, app_id: u32, wanted: usize, seed: u64) -> Result<Vec<Distinct>> {
    let snapshot = crate::embed::latest_snapshot(out_dir, app_id)?;

    // Ranked by a hash of the seed and the text hash, so the same corpus and seed give the same pool.
    let mut pool: Smallest<[u8; 32], (String, Vec<f32>)> = Smallest::new(POOL);
    crate::embed::for_each_vector(&snapshot, |hash, vector| {
        pool.offer(
            crate::bounded::rank(seed, "diverse", hash),
            (hash.to_owned(), vector.to_vec()),
        );
        Ok(())
    })?;
    let candidates = pool.take();
    Ok(farthest_first(&candidates, wanted))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Handout {
    pub review_id: String,
    pub language: String,
    pub novelty: f32,
    pub review: String,
}

/// Reviews whose text is already in the sample are skipped, so copypasta counts once.
///
/// # Errors
///
/// Fails if the capture or the embeddings cannot be read.
pub fn handout(out_dir: &Path, app_id: u32, wanted: usize, seed: u64) -> Result<Vec<Handout>> {
    let snapshot = crate::embed::latest_snapshot(out_dir, app_id)?;
    let drawn = draw(out_dir, app_id, wanted, seed)?;
    let novelty: std::collections::HashMap<&str, f32> = drawn
        .iter()
        .map(|pick| (pick.text_hash.as_str(), pick.novelty))
        .collect();

    // The first review with a given text is the one shown, which is arbitrary and stable.
    let mut found: std::collections::HashMap<String, Handout> = std::collections::HashMap::new();
    crate::capture::for_each_body(&snapshot, |id, language, body| {
        let hash = crate::embed::sha256_hex(body);
        if let Some(&novelty) = novelty.get(hash.as_str())
            && !found.contains_key(&hash)
        {
            found.insert(
                hash,
                Handout {
                    review_id: id.to_owned(),
                    language: language.to_owned(),
                    novelty,
                    review: body.to_owned(),
                },
            );
        }
        Ok(())
    })?;

    Ok(drawn
        .into_iter()
        .filter_map(|pick| found.remove(&pick.text_hash))
        .collect())
}

/// Keeps each vector's distance to its nearest chosen neighbour, updated by one dot product
/// per pick, so the cost is `wanted × pool` rather than `pool²`.
fn farthest_first(candidates: &[(String, Vec<f32>)], wanted: usize) -> Vec<Distinct> {
    let mut chosen = Vec::with_capacity(wanted.min(candidates.len()));

    // Starts at "infinitely far", so the first pick is whichever comes first.
    let mut nearest: Vec<f32> = vec![f32::INFINITY; candidates.len()];
    let mut taken = vec![false; candidates.len()];

    let mut pick = 0;
    for _ in 0..wanted.min(candidates.len()) {
        taken[pick] = true;
        let novelty = if nearest[pick].is_finite() {
            nearest[pick]
        } else {
            1.0
        };
        chosen.push(Distinct {
            text_hash: candidates[pick].0.clone(),
            novelty,
        });

        let just_chosen = &candidates[pick].1;
        let mut farthest = None::<(usize, f32)>;
        for (index, (_, vector)) in candidates.iter().enumerate() {
            if taken[index] {
                continue;
            }
            nearest[index] = nearest[index].min(1.0 - dot(vector, just_chosen));
            if farthest.is_none_or(|(_, best)| nearest[index] > best) {
                farthest = Some((index, nearest[index]));
            }
        }
        let Some((next, _)) = farthest else {
            break;
        };
        pick = next;
    }
    chosen
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(x: f32, y: f32) -> Vec<f32> {
        let norm = x.hypot(y);
        vec![x / norm, y / norm]
    }

    #[test]
    fn the_second_pick_is_the_farthest_point_from_the_first() {
        // The first is `a`, so the opposite one is second.
        let candidates = vec![
            ("a".to_owned(), unit(1.0, 0.0)),
            ("b".to_owned(), unit(1.0, 0.1)),
            ("c".to_owned(), unit(1.0, -0.1)),
            ("far".to_owned(), unit(-1.0, 0.0)),
        ];
        let chosen = farthest_first(&candidates, 2);
        assert_eq!(chosen[1].text_hash, "far");
        assert!(
            chosen[1].novelty > 1.9,
            "opposite unit vectors are two apart, got {}",
            chosen[1].novelty
        );
    }

    #[test]
    fn near_duplicates_are_chosen_last_if_at_all() {
        let candidates = vec![
            ("a".to_owned(), unit(1.0, 0.0)),
            ("a-again".to_owned(), unit(1.0, 0.001)),
            ("b".to_owned(), unit(0.0, 1.0)),
            ("c".to_owned(), unit(-1.0, 0.0)),
        ];
        let chosen: Vec<String> = farthest_first(&candidates, 3)
            .into_iter()
            .map(|d| d.text_hash)
            .collect();
        assert!(
            !chosen.iter().any(|hash| hash == "a-again"),
            "a near copy of something chosen adds nothing and should lose to anything else: \
             {chosen:?}"
        );
    }

    #[test]
    fn asking_for_more_than_there_is_returns_what_there_is() {
        let candidates = vec![("only".to_owned(), unit(1.0, 0.0))];
        assert_eq!(farthest_first(&candidates, 10).len(), 1);
        assert!(farthest_first(&[], 10).is_empty());
        assert!(farthest_first(&candidates, 0).is_empty());
    }

    #[test]
    fn of_two_equally_far_candidates_the_one_drawn_first_is_taken() {
        // The pool's order is the seed's, so the first of a tie keeps the draw stable.
        let candidates = vec![
            ("start".to_owned(), unit(1.0, 0.0)),
            ("up".to_owned(), unit(0.0, 1.0)),
            ("down".to_owned(), unit(0.0, -1.0)),
        ];
        let chosen: Vec<String> = farthest_first(&candidates, 2)
            .into_iter()
            .map(|d| d.text_hash)
            .collect();
        assert_eq!(chosen, ["start", "up"]);
    }

    fn corpus(out: &Path, reviews: &[(&str, &str)], vectors: &[(&str, Vec<f32>)]) {
        use arrow::{
            array::{ArrayRef, FixedSizeListBuilder, Float32Builder, StringBuilder},
            datatypes::{DataType, Field, Schema},
            record_batch::RecordBatch,
        };

        let snapshot = out.join("appid=1").join("snapshot=1");
        let mut writer =
            crate::capture::CaptureWriter::create(&snapshot.join("shard-0000.parquet"), 1).unwrap();
        let rows: Vec<serde_json::Value> = reviews
            .iter()
            .map(|(id, text)| {
                serde_json::json!({"recommendationid": id, "review": text, "language": "english"})
            })
            .collect();
        writer.write(&rows.iter().collect::<Vec<_>>()).unwrap();
        writer.close().unwrap();

        let width = i32::try_from(vectors[0].1.len()).unwrap();
        let schema = std::sync::Arc::new(Schema::new(vec![
            Field::new("text_sha256", DataType::Utf8, false),
            Field::new(
                "embedding",
                DataType::FixedSizeList(
                    std::sync::Arc::new(Field::new("item", DataType::Float32, true)),
                    width,
                ),
                false,
            ),
        ]));
        let mut hashes = StringBuilder::new();
        let mut floats = FixedSizeListBuilder::new(Float32Builder::new(), width);
        for (text, vector) in vectors {
            hashes.append_value(crate::embed::sha256_hex(text));
            floats.values().append_slice(vector);
            floats.append(true);
        }
        let columns: Vec<ArrayRef> = vec![
            std::sync::Arc::new(hashes.finish()),
            std::sync::Arc::new(floats.finish()),
        ];
        let batch = RecordBatch::try_new(std::sync::Arc::clone(&schema), columns).unwrap();
        let file = std::fs::File::create(snapshot.join("embeddings.parquet")).unwrap();
        let mut writer = parquet::arrow::ArrowWriter::try_new(file, schema, None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
    }

    #[test]
    fn a_handout_is_the_draw_in_its_order_with_each_text_shown_once() {
        let out = crate::tempdir::Dir::new();
        corpus(
            out.path(),
            &[
                ("1", "great game"),
                ("2", "crashes on launch"),
                ("3", "great game"),
                ("4", "the story is long"),
            ],
            &[
                ("great game", unit(1.0, 0.0)),
                ("crashes on launch", unit(-1.0, 0.0)),
                ("the story is long", unit(0.0, 1.0)),
            ],
        );

        let drawn = draw(out.path(), 1, 3, 7).unwrap();
        let hashes: std::collections::HashSet<&str> =
            drawn.iter().map(|pick| pick.text_hash.as_str()).collect();
        assert_eq!(drawn.len(), 3);
        assert_eq!(hashes.len(), 3, "every distinct text is drawn once");

        let handed = handout(out.path(), 1, 3, 7).unwrap();
        let in_order: Vec<String> = handed
            .iter()
            .map(|review| crate::embed::sha256_hex(&review.review))
            .collect();
        let drawn_order: Vec<String> = drawn.into_iter().map(|pick| pick.text_hash).collect();
        assert_eq!(in_order, drawn_order);
        let copied = handed
            .iter()
            .find(|review| review.review == "great game")
            .unwrap();
        assert_eq!(
            copied.review_id, "1",
            "the first review with a text is the one shown"
        );
        assert_eq!(copied.language, "english");
    }

    #[test]
    fn novelty_never_rises_along_the_draw() {
        let candidates: Vec<(String, Vec<f32>)> = (0_u8..40)
            .map(|i| {
                let angle = f32::from(i) * 0.157;
                (i.to_string(), unit(angle.cos(), angle.sin()))
            })
            .collect();
        let chosen = farthest_first(&candidates, 12);
        for pair in chosen.windows(2).skip(1) {
            assert!(
                pair[1].novelty <= pair[0].novelty + 1e-6,
                "each pick is the farthest left, so novelty can only fall: {} then {}",
                pair[0].novelty,
                pair[1].novelty
            );
        }
    }
}
