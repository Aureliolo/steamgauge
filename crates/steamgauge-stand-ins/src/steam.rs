use std::{
    collections::HashSet,
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::{Value, json};

use crate::stand_in::{Answer, Asked};

#[must_use]
pub fn summary_of(total: usize) -> Answer {
    Answer::json(&json!({"response": {
        "query_summary": {
            "num_reviews": 0,
            "total_reviews": total,
            "total_positive": total,
            "total_negative": 0,
            "review_score_desc": "Very Positive",
        },
        "cursor": "*",
    }}))
}

#[must_use]
pub fn counting(asked: &Asked) -> bool {
    asked.input()["num_per_page"] == 1
}

#[must_use]
pub fn name_of_the_game(app_id: u32, name: &str) -> Answer {
    Answer::json(&json!({
        app_id.to_string(): {"success": true, "data": {"name": name}}
    }))
}

#[must_use]
pub fn offset(asked: &Asked) -> usize {
    asked.input()["cursor"]
        .as_str()
        .and_then(|cursor| cursor.strip_prefix("at"))
        .and_then(|at| at.parse().ok())
        .unwrap_or(0)
}

#[must_use]
pub fn page_of(served: &[Value], from: usize, page: usize) -> Answer {
    let to = (from + page).min(served.len());
    let next = if from < served.len() { to } else { from };
    let reviews = served.get(from..to).unwrap_or(&[]);
    Answer::json(&json!({"response": {
        "query_summary": {"num_reviews": reviews.len()},
        "reviews": reviews,
        "cursor": format!("at{next}"),
    }}))
}

/// # Panics
pub fn valve(
    app_id: u32,
    page: usize,
    reviews: Vec<Value>,
    stalled: Option<i64>,
    stalls: usize,
) -> impl Fn(&Asked) -> Answer + Send + Sync + 'static {
    let walks = AtomicUsize::new(0);
    move |asked| {
        if asked.path() == "/api/appdetails" {
            return name_of_the_game(app_id, "A Game");
        }
        let input = asked.input();
        let (start, end) = (
            input["date_range_start"].as_i64().unwrap_or(i64::MIN),
            input["date_range_end"].as_i64().unwrap_or(i64::MAX),
        );
        let mut served: Vec<Value> = reviews
            .iter()
            .filter(|review| (start..=end).contains(&review["timestamp_created"].as_i64().unwrap()))
            .cloned()
            .collect();
        let by_edit = input["filter"] == 2;
        let order = if by_edit {
            "timestamp_updated"
        } else {
            "timestamp_created"
        };
        served.sort_by_key(|review| std::cmp::Reverse(review[order].as_i64()));
        if counting(asked) {
            let distinct: HashSet<&str> = served
                .iter()
                .filter_map(|review| review["recommendationid"].as_str())
                .collect();
            return summary_of(distinct.len());
        }
        let from = offset(asked);
        if stalled == Some(start) && !by_edit {
            let walked = if from == 0 {
                walks.fetch_add(1, Ordering::Relaxed) + 1
            } else {
                walks.load(Ordering::Relaxed)
            };
            if walked <= stalls && from > 0 {
                return page_of(&served, served.len(), page);
            }
        }
        page_of(&served, from, page)
    }
}

/// # Panics
pub fn edits(
    app_id: u32,
    since: i64,
    pages: Vec<Vec<Value>>,
    total: usize,
) -> impl Fn(&Asked) -> Answer + Send + Sync + 'static {
    move |asked| {
        if asked.path() == "/api/appdetails" {
            return name_of_the_game(app_id, "A Game");
        }
        if counting(asked) {
            return summary_of(total);
        }
        assert_eq!(asked.input()["filter"], 2, "the sweep walks by last edit");
        assert!(
            asked.input()["date_range_end"].as_i64() > Some(since),
            "the sweep asks up to its own start, which no other caller has asked"
        );
        let at = offset(asked);
        let next = if at < pages.len() { at + 1 } else { at };
        let reviews = pages.get(at).cloned().unwrap_or_default();
        Answer::json(&json!({"response": {
            "query_summary": {"num_reviews": reviews.len()},
            "reviews": reviews,
            "cursor": format!("at{next}"),
        }}))
    }
}
