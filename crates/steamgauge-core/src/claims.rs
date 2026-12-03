//! Splits a review into the separate points it makes.
//!
//! One vector for a multi-topic review is an average nearest to none of them. The split is
//! mechanical: sentence terminators and nothing else, no grammar, model or language detection. A
//! wrong split costs one claim in the wrong category, which is measurable.

/// Marks a template offers as options, ticked or blank. A lone cross is deliberately absent. It is a
/// rejected option in one template and a listed fault in the next, so any reading of it is
/// wrong as often as right.
const BALLOT_BOXES: [char; 10] = [
    '\u{2610}',
    '\u{2611}',
    '\u{2612}',
    '\u{25A1}',
    '\u{2713}',
    '\u{2714}',
    '\u{2705}',
    '\u{1F532}',
    '\u{1F533}',
    '\u{2B1C}',
];

/// A bare "x" answers a template as surely as a tick character does.
const TICKED: [char; 6] = [
    '\u{2611}', '\u{2612}', '\u{2713}', '\u{2714}', '\u{2705}', 'x',
];

/// What Steam leaves where its filter objected to a word. The web API returns the word itself,
/// so one of these stands for any one character ([`same_words`]).
const CENSORED: char = '\u{2665}';

pub(crate) fn same_words(marked: &str, plain: &str) -> bool {
    let mut plain = plain.chars();
    marked.chars().all(|ch| {
        plain
            .next()
            .is_some_and(|other| ch == other || ch == CENSORED)
    }) && plain.next().is_none()
}

/// Each run's first character and length, both counted in characters. A reader who holds the
/// words and not the kept text puts the marks back from these.
pub(crate) fn censored_runs(text: &str) -> Vec<(u32, u32)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (at, _) in text.chars().enumerate().filter(|(_, ch)| *ch == CENSORED) {
        match runs.last_mut() {
            Some((first, length)) if *first + *length == at => *length += 1,
            _ => runs.push((at, 1)),
        }
    }
    runs.into_iter()
        .filter_map(|(at, length)| Some((u32::try_from(at).ok()?, u32::try_from(length).ok()?)))
        .collect()
}

/// Two could be somebody typing a checkmark to agree with themselves. Three is a form.
const BOXES_OF_A_TEMPLATE: usize = 3;

/// "Stunning visual, calm music, epic story" is three parts of weight fifteen and under. "The
/// combat, which took a while to click, is superb" has a middle of weight twenty-seven and stays
/// one thought.
const SHORT_PART: usize = 18;

/// "Yes, yes, yes." is no list. A part must also be two words, a thing and something said of it.
const LEAST_PART: usize = 6;

/// "Top left of the screen." answers "Want to see your objectives?". A paragraph after a
/// question is a point of its own.
const SHORT_ANSWER: usize = 30;

/// Below this a piece is a fragment: "Yes." and "10/10." join a neighbour rather than count as
/// points.
const MIN_CLAIM_WEIGHT: usize = 12;

/// Weight of one character of a script written without spaces, against a Latin one. A Japanese
/// sentence is eight characters where its English translation is thirty.
const DENSE_CHARACTER: usize = 3;

/// Sentence terminators across the scripts reviews arrive in. A semicolon is deliberately
/// absent: `It's not just a game; it's an experience` is one thought.
const TERMINATORS: [char; 9] = [
    '.', '!', '?', '\u{2026}', '\u{3002}', '\u{FF01}', '\u{FF1F}', '\u{06D4}', '\u{0964}',
];

/// Never empty for text with a word in it: a review that terminates nothing is one claim. Empty
/// for a review that is only a drawing.
#[must_use]
pub fn split(text: &str) -> Vec<std::borrow::Cow<'_, str>> {
    claims_of(text)
        .into_iter()
        .map(|(_, claim)| claim)
        .collect()
}

/// Byte ranges rather than text, so a published dataset carries labels as spans of reviews
/// anyone can fetch, without redistributing any.
#[must_use]
pub fn spans(text: &str) -> Vec<std::ops::Range<usize>> {
    claims_of(text).into_iter().map(|(at, _)| at).collect()
}

/// The one name a claim has: labels, readings and draws carry only this, so none needs to know
/// which rules cut it.
pub type Span = (u32, u32);

/// Every claim as its byte range and its text with markup removed. Both together, because
/// computing them separately invites them to disagree and label the wrong span.
#[must_use]
pub fn claims_of(text: &str) -> Vec<(std::ops::Range<usize>, std::borrow::Cow<'_, str>)> {
    let mut pieces: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut open_brackets = 0_i32;
    let mut heading = false;
    let mut chars = text.char_indices().peekable();

    while let Some((at, ch)) = chars.next() {
        if ch == '['
            && let Some((after, kind)) = markup_at(text, at)
        {
            while chars.peek().is_some_and(|(next, _)| *next < after) {
                chars.next();
            }
            let cut = match kind {
                Markup::Break => Some(at),
                Markup::Skip => None,
                Markup::Heading { closing: false } => {
                    heading = opens_a_heading(text, start, at);
                    heading.then_some(at)
                }
                Markup::Heading { closing: true } => std::mem::take(&mut heading).then_some(after),
            };
            if let Some(cut) = cut
                && !says_nothing(&text[start..cut])
            {
                pieces.push((start, cut));
                start = cut;
            }
            continue;
        }
        if let Some(open) = quote_state(ch, quoted) {
            quoted = open;
        }
        match ch {
            '(' | '\u{FF08}' => open_brackets += 1,
            ')' | '\u{FF09}' => open_brackets = (open_brackets - 1).max(0),
            _ => {}
        }
        // A full stop inside a quotation or an aside does not end the sentence. "Так денег
        // никто не даст. Давай по-новой" is one joke.
        let ends = if ch == '\n' {
            // A line ending on a comma was wrapped by hand mid-sentence.
            !ends_on_a_comma(&text[start..at])
        } else if quoted || open_brackets > 0 || inside_a_link(text, at) {
            false
        } else if ch == '.' {
            // The ambiguous terminator, with the ellipsis below. Every other one in TERMINATORS
            // ends a thought wherever it appears, including full-width stops with no space near
            // them.
            !numbers_a_list(&text[start..at])
                && !continues_a_number(text, at)
                && !abbreviates(text, at)
                && !a_russian_abbreviation(text, at)
                && !continues_a_word(text, at)
        } else if ch == '\u{2026}' {
            !trails_off(past_markup(text, at + ch.len_utf8()))
        } else {
            TERMINATORS.contains(&ch)
        };

        if !ends {
            continue;
        }

        // A run with no words, a blank line or a bare `[list]`, stays in front of the next
        // piece, where its markup belongs.
        let end = run_out(text, &mut chars, at + ch.len_utf8(), ch == '\n');
        if !says_nothing(&text[start..end]) {
            pieces.push((start, end));
            start = end;
        }
    }

    if !says_nothing(&text[start..]) {
        pieces.push((start, text.len()));
    }

    // Template claims are short on purpose: an answer to a heading is "Beautiful", which the
    // fragment joiner would glue to the next answer and the list splitter would cut again.
    let filled_in = a_filled_in_template(text);
    let pieces = filled_in.clone().unwrap_or_else(|| {
        join_the_fragments(text, pieces)
            .into_iter()
            .flat_map(|piece| listed_points(text, piece))
            .collect()
    });

    pieces
        .into_iter()
        .filter_map(|(from, to)| tidied(text, from, to))
        .filter_map(|at| {
            let piece = &text[at.clone()];
            let cleaned = without_markup(piece);
            // The span runs from the heading to the answer over the declined options between
            // them, since a span is one byte range. They are not part of what anybody said.
            let cleaned = if filled_in.is_some() {
                the_heading_and_its_answer(&cleaned)
            } else {
                // A form nobody filled in is not a template, so it was split as prose. Its
                // blank lines are still declined options and mean the opposite of what they
                // say.
                without_the_declined(cleaned)
            };
            let cleaned = cleaned.trim();
            if carries_no_proposition(cleaned) {
                return None;
            }
            let claim = if cleaned.len() == piece.len() {
                std::borrow::Cow::Borrowed(piece)
            } else {
                std::borrow::Cow::Owned(cleaned.to_owned())
            };
            Some((at, claim))
        })
        .collect()
}

/// Drops the lines of a form its author left blank. Returned untouched where there are none,
/// nearly every claim, so the caller keeps its borrow.
fn without_the_declined(piece: String) -> String {
    if !piece
        .lines()
        .any(|line| option_mark(line.trim()) == Some(false))
    {
        return piece;
    }
    piece
        .lines()
        .filter(|line| option_mark(line.trim()) != Some(false))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Keeps the heading and the last ticked option. The span also passes over the declined options
/// between, and any ticked ones that have a piece of their own. Neither is inside what this claim
/// says.
fn the_heading_and_its_answer(piece: &str) -> String {
    let lines: Vec<&str> = piece.lines().collect();
    let answer = lines
        .iter()
        .rposition(|line| option_mark(line.trim()) == Some(true));
    lines
        .iter()
        .enumerate()
        .filter(|(which, line)| {
            let bare = line.trim();
            !bare.is_empty()
                && !is_a_drawn_line(line)
                && (option_mark(bare).is_none() || Some(*which) == answer)
        })
        .map(|(_, line)| *line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Cuts a filled-in template into what its author chose: the ticked boxes, under the heading
/// that says whether ticking was praise or complaint.
///
/// Drawings are not handled here: a picture has no answer to hang the rest of the review on,
/// and taking one would glue every paragraph into one claim.
///
/// `None` where the review is not a template.
fn a_filled_in_template(text: &str) -> Option<Vec<(usize, usize)>> {
    let lines: Vec<(usize, &str)> = text
        .split_inclusive('\n')
        .scan(0, |at, line| {
            let start = *at;
            *at += line.len();
            Some((start, line))
        })
        .collect();

    let boxed = lines
        .iter()
        .filter(|(_, line)| line.trim_start().starts_with(BALLOT_BOXES))
        .count();
    // Nothing ticked is nothing filled in, so a picture drawn out of squares is not a template.
    // Taking it over glued every paragraph of the review into one claim.
    let answered = lines
        .iter()
        .any(|(_, line)| option_mark(line.trim()) == Some(true));
    if boxed < BOXES_OF_A_TEMPLATE || !answered {
        return None;
    }

    // A heading above the options is what the ticked one answers, so it stays in front of it:
    // "{ Graphics }" and "Beautiful" are one claim.
    let mut pieces: Vec<(usize, usize)> = Vec::new();
    let mut held: Option<usize> = None;
    let mut used = false;
    for (at, line) in &lines {
        let end = at + line.len();
        let bare = line.trim();
        match option_mark(bare) {
            // An option nobody chose. Not a claim, and not a heading for the next one.
            Some(false) => {}
            Some(true) => {
                // The heading is not consumed: "Recommended for:" introduces every box under
                // it, so three ticks are three claims about the audience.
                pieces.push((held.unwrap_or(*at), end));
                used = true;
            }
            None => {
                if bare.is_empty() || is_a_drawn_line(line) {
                    continue;
                }
                // A line below an answered group starts a new one, and heads the options under
                // it rather than those already answered.
                if used {
                    held = None;
                    used = false;
                }
                // Anything that is not an option heads the options under it, unless nothing
                // follows, in which case it is a claim of its own.
                held = Some(held.unwrap_or(*at));
            }
        }
    }
    if let Some(from) = held
        && !used
    {
        pieces.push((from, text.len()));
    }
    Some(pieces)
}

/// A box is unambiguous in either state. A bare "x" counts only where a space follows it, so
/// "x2 speed is great" stays a sentence.
fn option_mark(bare: &str) -> Option<bool> {
    let mut chars = bare.chars();
    let first = chars.next()?;
    if BALLOT_BOXES.contains(&first) {
        // A mark followed by another mark is a score bar, not a box:
        // "\u{1F533}\u{1F533}\u{1F532}\u{1F532} 8/10" would read as rejections of nothing.
        let next = chars.next();
        if next.is_some_and(|after| BALLOT_BOXES.contains(&after)) {
            return None;
        }
        return Some(TICKED.contains(&first));
    }
    let crossed = first == 'x' || first == 'X';
    (crossed && chars.next().is_some_and(char::is_whitespace)).then_some(true)
}

/// Nothing a build should hand anybody as a claim: a declined template option, whose words mean
/// the opposite of what they say, or no proposition at all.
///
/// Public because stored claims from earlier cuts still hold these, so every door they come
/// back through asks: the gold draw, the gold ingest and the training export.
#[must_use]
pub fn is_not_a_claim(text: &str) -> bool {
    option_mark(text.trim_start()) == Some(false) || carries_no_proposition(text.trim())
}

/// Digits survive, since `9/10` is a verdict. Needs two alphanumerics anywhere, not two in a
/// row, which would drop `5/5` and `N/A`, or one in a script that writes a word per character.
/// Counting marks against words would delete "It is GREAT !!!!!!!!" along with the drawings.
fn carries_no_proposition(claim: &str) -> bool {
    let (mut words, mut whole_word) = (0_usize, false);
    for ch in claim.chars().filter(|c| *c != CENSORED) {
        if ch.is_alphanumeric() {
            words += 1;
            whole_word |= writes_a_word_in_one_character(ch);
        }
    }
    words == 0 || (words == 1 && !whole_word) || an_ornament(claim)
}

/// A letter drawn into a line is not a word: `══ஜ۩۞۩ஜ══` and `T_T` repeat one letter alone
/// among marks. Different letters, digits and word-per-character scripts still count.
fn an_ornament(claim: &str) -> bool {
    let chars: Vec<char> = claim.chars().filter(|ch| *ch != CENSORED).collect();
    let mut letter = None;
    for (at, ch) in chars.iter().enumerate() {
        if !ch.is_alphanumeric() {
            continue;
        }
        // Two letters side by side are a word, which the second of them finds behind it.
        let follows_another = at
            .checked_sub(1)
            .is_some_and(|before| chars[before].is_alphanumeric());
        if ch.is_numeric()
            || writes_a_word_in_one_character(*ch)
            || letter.is_some_and(|seen| seen != *ch)
            || follows_another
        {
            return false;
        }
        letter = Some(*ch);
    }
    letter.is_some()
}

/// Han, kana and Hangul write a word in a character or two, so the two-character test would
/// throw away the shortest reviews.
const fn writes_a_word_in_one_character(ch: char) -> bool {
    matches!(ch,
        '\u{3040}'..='\u{30FF}'      // kana
        | '\u{3400}'..='\u{4DBF}'    // Han, extension A
        | '\u{4E00}'..='\u{9FFF}'    // Han
        | '\u{AC00}'..='\u{D7AF}'    // Hangul syllables
        | '\u{F900}'..='\u{FAFF}'    // Han, compatibility
    )
}

fn is_a_drawn_line(line: &str) -> bool {
    let bare = line.trim();
    !bare.is_empty() && bare.chars().count() > 1 && !bare.chars().any(char::is_alphanumeric)
}

/// Runs the boundary at `end` out over further terminators, whitespace and a following
/// emoticon: "Wait... what?!" is one boundary, and ":D" colours the sentence before it. An
/// emoticon is not taken past a line break, where a dash is the next bullet. The boundary itself
/// may be that break.
fn run_out(
    text: &str,
    chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
    mut end: usize,
    mut broke_the_line: bool,
) -> usize {
    loop {
        while let Some(&(next_at, next)) = chars.peek() {
            if next.is_whitespace() || TERMINATORS.contains(&next) {
                broke_the_line |= next == '\n';
                end = next_at + next.len_utf8();
                chars.next();
            } else {
                break;
            }
        }
        let token = text[end..].split(char::is_whitespace).next().unwrap_or("");
        if broke_the_line || !is_an_emoticon(token) {
            return end;
        }
        end += token.len();
        while chars.peek().is_some_and(|&(next_at, _)| next_at < end) {
            chars.next();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Markup {
    /// Starts a new point: a list item, a rule, a table cell.
    Break,
    /// Styling around text that carries on: bold, italic, spoiler, a link.
    Skip,
    /// A heading tag, which is a point of its own where it opens a line and emphasis where
    /// a reviewer opened it mid-sentence.
    Heading { closing: bool },
}

/// A heading is a block on Steam, so one opened mid-sentence wanted bold text and the sentence
/// runs through it. At the start of a line or point, or after a sentence ended, it is a
/// heading. Markup does not count as written, so a heading after `[/list]` still starts its
/// line.
fn opens_a_heading(text: &str, start: usize, at: usize) -> bool {
    let since = &text[start..at];
    let on_this_line = since.rsplit('\n').next().unwrap_or(since);
    let written = without_markup(on_this_line);
    let written = written.trim_end();
    written.is_empty() || written.ends_with(TERMINATORS)
}

/// Tags that separate points. Everything else wraps a point without interrupting it.
const BREAKING_TAGS: [&str; 9] = [
    "*", "hr", "list", "olist", "quote", "table", "tr", "td", "th",
];

fn ends_on_a_comma(piece: &str) -> bool {
    piece.trim_end().ends_with([',', '\u{FF0C}', '\u{3001}'])
}

/// Three or more short parts is a list, not prose. Left alone where the piece holds a quotation
/// or bracket. A part must be two words, or a character of a script written without
/// spaces: weight alone cut "The gameplay, however, is rudimentary" into three. Runs after fragments are joined, since a list's parts are shorter
/// than a claim on purpose.
fn listed_points(text: &str, (from, to): (usize, usize)) -> Vec<(usize, usize)> {
    let piece = &text[from..to];
    if piece.contains([
        '"', '(', ')', '\u{201C}', '\u{201D}', '\u{FF08}', '\u{FF09}',
    ]) {
        return vec![(from, to)];
    }
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut part_start = from;
    for (offset, ch) in piece.char_indices() {
        if matches!(ch, ',' | '\u{FF0C}' | '\u{3001}') {
            parts.push((part_start, from + offset));
            part_start = from + offset + ch.len_utf8();
        }
    }
    parts.push((part_start, to));

    let short = parts.len() >= 3
        && parts.iter().all(|&(start, end)| {
            let part = text[start..end].trim();
            (LEAST_PART..=SHORT_PART).contains(&weight(part)) && says_something_about_a_thing(part)
        });
    if short { parts } else { vec![(from, to)] }
}

fn says_something_about_a_thing(part: &str) -> bool {
    part.split_whitespace().nth(1).is_some() || part.chars().any(writes_without_spaces)
}

/// A tag is written on one line: a bracket opened on a template's heading and closed at the end
/// of a later answer is two typed brackets. Read as a tag it would swallow the answers between
/// and put claims out of order.
fn markup_at(text: &str, at: usize) -> Option<(usize, Markup)> {
    const LONGEST_TAG: usize = 200;

    let rest = &text[at + 1..];
    let end = rest
        .char_indices()
        .take(LONGEST_TAG)
        .take_while(|&(_, ch)| ch != '\n')
        .find_map(|(offset, ch)| (ch == ']').then_some(offset))?;
    let inside = &rest[..end];
    if inside.is_empty() {
        return None;
    }

    let closing = inside.starts_with('/');
    let name = inside
        .split(['=', ' '])
        .next()
        .unwrap_or(inside)
        .trim_start_matches('/')
        .to_ascii_lowercase();
    // A tag name is letters, digits or the list bullet. Anything else is a typed bracket, and
    // "[10/10]" is a claim rather than markup.
    if name.is_empty()
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '*')
    {
        return None;
    }

    let kind = if matches!(name.as_str(), "h1" | "h2" | "h3") {
        Markup::Heading { closing }
    } else if BREAKING_TAGS.contains(&name.as_str()) {
        Markup::Break
    } else {
        Markup::Skip
    };
    Some((at + 1 + end + 1, kind))
}

fn says_nothing(piece: &str) -> bool {
    without_markup(piece).trim().is_empty()
}

fn without_markup(piece: &str) -> String {
    let mut clean = String::with_capacity(piece.len());
    let mut at = 0;
    while at < piece.len() {
        let ch = piece[at..].chars().next().unwrap_or('\0');
        if ch == '['
            && let Some((after, _)) = markup_at(piece, at)
        {
            at = after;
            continue;
        }
        clean.push(ch);
        at += ch.len_utf8();
    }
    clean
}

/// A form's claim is handed out as heading and answer, so the words are sought in order. A
/// censor mark stands for any one character ([`same_words`]). False where the span is empty,
/// runs past the text or starts or ends inside a character.
pub(crate) fn holds_words(text: &str, start: u32, end: u32, handed: &str) -> bool {
    bytes_at(text, start, end).is_some_and(|bytes| {
        if bytes.len() == handed.len() {
            return bytes.split_whitespace().eq(handed.split_whitespace());
        }
        let clean = without_markup(bytes);
        let mut written = clean.split_whitespace();
        handed
            .split_whitespace()
            .all(|word| written.any(|own| same_words(word, own)))
    })
}

/// Also holds no word the handed claim lacks: a claim drawn again under a finer cut can be the
/// first words of the label's claim, and [`holds_words`] alone would accept it.
pub(crate) fn holds_only_words(text: &str, start: u32, end: u32, handed: &str) -> bool {
    holds_words(text, start, end, handed)
        && bytes_at(text, start, end).is_some_and(|bytes| {
            without_markup(bytes).split_whitespace().count() == handed.split_whitespace().count()
        })
}

/// `None` where the span is empty, runs past the text or starts or ends inside a character.
fn bytes_at(text: &str, start: u32, end: u32) -> Option<&str> {
    let (Ok(start), Ok(end)) = (usize::try_from(start), usize::try_from(end)) else {
        return None;
    };
    // `get` is `None` past the end of the text and inside a character.
    (start < end).then(|| text.get(start..end)).flatten()
}

/// Inside an address "?" starts a query string and "." separates a hostname.
fn inside_a_link(text: &str, at: usize) -> bool {
    // Stepping over the whitespace by its own width rather than by one: reviews are full of
    // non-breaking spaces, and a byte past the start of one is not a character boundary.
    let token_start = text[..at]
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
        .map_or(0, |(index, ch)| index + ch.len_utf8());
    let token = &text[token_start..at];
    token.contains("://") || token.contains("www.")
}

/// The straight double quote is both, so it toggles. Paired forms do not: a review full of 「」
/// would otherwise flip state on every mark.
const fn quote_state(ch: char, quoted: bool) -> Option<bool> {
    match ch {
        '"' => Some(!quoted),
        '\u{201C}' | '\u{00AB}' | '\u{300C}' | '\u{300E}' => Some(true),
        '\u{201D}' | '\u{00BB}' | '\u{300D}' | '\u{300F}' => Some(false),
        _ => None,
    }
}

/// Strips whitespace, list marks and markup so the span names words: a label pointing at `[*]`
/// is a label on a tag.
///
/// Public because a label made against an older cut may carry the tag, and [`words_at`] brings it
/// through here.
#[must_use]
pub fn tidied(text: &str, from: usize, to: usize) -> Option<std::ops::Range<usize>> {
    // A comma in front of a point is the end of the point before it, left behind by a cut.
    const MARKERS: [char; 11] = [
        '-', '+', '*', '\u{2022}', '\u{00B7}', '\u{2013}', '\u{2014}', '>', ',', '\u{FF0C}',
        '\u{3001}',
    ];

    if !text.is_char_boundary(from) || !text.is_char_boundary(to) || from > to {
        return None;
    }

    let front = |mut start: usize, end: usize| loop {
        let trimmed = text[start..end].trim_start().trim_start_matches(MARKERS);
        let mut next = end - trimmed.len();
        // A tag that opens inside this piece and closes outside it belongs to the review
        // rather than to the claim, and stepping past its end would walk off the piece.
        if trimmed.starts_with('[')
            && let Some((after, _)) = markup_at(text, next)
            && after <= end
        {
            next = after;
        }
        if next == start {
            return start;
        }
        start = next;
    };

    // "1." and "2)" in front of a point are numbering, and so is every one after it. Once is
    // not enough: "1. 2. The point" would name other bytes than the claim, and a label made on
    // it would join no claim.
    let mut start = front(from, to);
    while let Some(marker) = numbering(&text[start..to]) {
        start = front(start + marker, to);
    }

    let mut end = to;
    loop {
        let trimmed = text[start..end].trim_end();
        let stripped = trimmed.trim_end_matches(MARKERS).trim_end();
        // Only where something is left: a claim of nothing but dashes is a divider, kept whole
        // for the no-proposition check to drop.
        let mut next = start
            + if stripped.is_empty() {
                trimmed.len()
            } else {
                stripped.len()
            };
        if let Some(open) = markup_ending_at(text, start, next) {
            next = open;
        }
        if next == end {
            break;
        }
        end = next;
    }

    (start < end).then_some(start..end)
}

/// The length of a list number such as "1." or "2)" in front of a point. Not where a digit follows the mark: "9.5/10" and "1:30" would lose their first digit, and a
/// score that changes is the worst thing a claim can lose.
fn numbering(piece: &str) -> Option<usize> {
    let digits = piece.bytes().take_while(u8::is_ascii_digit).count();
    let rest = piece[digits..].strip_prefix(['.', ')', ':'])?;
    ((1..=3).contains(&digits)
        && !rest.starts_with(|ch: char| ch.is_ascii_digit())
        && !rest.trim_start().is_empty())
    .then_some(digits + 1)
}

/// The one door through which a stored span is compared with a cut, so the measure's join and
/// the draw's check agree.
#[must_use]
pub fn words_at(text: &str, start: u32, end: u32) -> Option<Span> {
    let words = tidied(text, start as usize, end as usize)?;
    Some((
        u32::try_from(words.start).ok()?,
        u32::try_from(words.end).ok()?,
    ))
}

fn markup_ending_at(text: &str, from: usize, end: usize) -> Option<usize> {
    if !text[..end].ends_with(']') {
        return None;
    }
    let open = text[from..end].rfind('[')? + from;
    let (after, _) = markup_at(text, open)?;
    (after == end).then_some(open)
}

/// Splitting at the stop of "1. The interface is unusable" would leave "1." as a claim about
/// nothing.
fn numbers_a_list(so_far: &str) -> bool {
    let trimmed = so_far.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '(');
    !trimmed.is_empty() && trimmed.len() <= 3 && trimmed.chars().all(|ch| ch.is_ascii_digit())
}

/// Whether the last line is a bare list marker such as "1." or "a)". "The Good [/h1]\n1." is a
/// title and a number, and left alone the point after it would carry no sign of which half of
/// the review it is in.
fn ends_on_a_list_marker(written: &str) -> bool {
    let line = written.trim_end().rsplit(['\n', '\r']).next().unwrap_or("");
    let trimmed = line.trim();
    let Some(marker) = trimmed.strip_suffix(['.', ')', ':']) else {
        return false;
    };
    !marker.is_empty()
        && marker.len() <= 3
        && (marker.chars().all(|ch| ch.is_ascii_digit())
            || marker.chars().all(|ch| ch.is_ascii_alphabetic()))
}

/// A list rather than a rule: any rule general enough to catch "ca." also catches "fun.". Not
/// only English.
const ABBREVIATIONS: [&str; 49] = [
    "mr", "mrs", "ms", "dr", "prof", "vs", "etc", "eg", "ie", "approx", "max", "vol", "ch", "pp",
    "st", "inc", "ltd", "jr", "sr", "ca", "bzw", "evtl", "ggf", "usw", "zb", "dh", "uvm", "inkl",
    "bspw", "eig", "sog", "bzgl", "env", "ecc", "def", "ed", "ver", "vers", "esp", "resp", "orig",
    "hrs", "hr", "min", "sec", "avg", "lvl", "ep", "ect",
];

/// Written with or without the stops inside: "i.e." and "z.B." are "ie" and "zb" with their
/// dots taken out.
fn abbreviates(text: &str, at: usize) -> bool {
    let word_start = text[..at]
        .char_indices()
        .rev()
        .find(|(_, ch)| !ch.is_alphabetic() && *ch != '.')
        .map_or(0, |(index, ch)| index + ch.len_utf8());
    let word: String = text[word_start..at]
        .chars()
        .filter(|ch| *ch != '.')
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    ABBREVIATIONS.contains(&word.as_str())
}

/// Apart from [`ABBREVIATIONS`] because Russian writes them "т.е." and "т. е.", and the spaced
/// form is two words to [`abbreviates`]. A review in capitals writes "Т.К.", so Cyrillic is
/// read in either case.
const RUSSIAN_ABBREVIATIONS: [&str; 5] = ["т.е", "т.к", "т.ч", "напр", "доп"];

/// Russian abbreviations that end a sentence about as often as they sit inside it, such as "и
/// т.д." and units after a number. "крафт, стройка и т.д. Играть интересно" is two points and
/// "крафт, стройка и т.д. и всё это затягивает" is one. They hold only before a lowercase word.
const RUSSIAN_ENDINGS_BEFORE_A_CAPITAL: [&str; 15] = [
    "т.д", "т.п", "тд", "тп", "см", "др", "ч", "мин", "сек", "руб", "р", "тыс", "млн", "млрд", "г",
];

/// Asked only after a Cyrillic letter, so no review in another script splits differently.
fn a_russian_abbreviation(text: &str, at: usize) -> bool {
    if !text[..at].chars().next_back().is_some_and(is_cyrillic) {
        return false;
    }
    // The longest form is four letters and a stop. A few more characters leave room for the
    // spaces of "т. е." and the boundary in front of it.
    let from = text[..at]
        .char_indices()
        .rev()
        .nth(11)
        .map_or(0, |(index, _)| index);
    let before = closed_up(&text[from..at]);
    let rest = text[at + 1..].trim_start();

    if RUSSIAN_ABBREVIATIONS
        .iter()
        .any(|form| ends_on_the_word(&before, form))
    {
        return true;
    }
    if RUSSIAN_ENDINGS_BEFORE_A_CAPITAL
        .iter()
        .any(|form| ends_on_the_word(&before, form))
    {
        return rest.chars().next().is_some_and(char::is_lowercase);
    }
    // The first stop of "т. е.": which form it begins, and so whether it holds, is answered at
    // the second.
    let mut ahead = rest.chars();
    let (Some(half), Some('.')) = (ahead.next(), ahead.next()) else {
        return false;
    };
    let form = format!("т.{}", lowercase_cyrillic(half));
    ends_on_the_word(&before, "т")
        && RUSSIAN_ABBREVIATIONS
            .iter()
            .chain(&RUSSIAN_ENDINGS_BEFORE_A_CAPITAL)
            .any(|known| *known == form)
}

/// Text with Cyrillic capitals lowered and the spaces after a stop taken out, so "Т. Е" and
/// "т.е" read alike.
fn closed_up(text: &str) -> String {
    let mut closed = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_whitespace() && closed.ends_with('.') {
            continue;
        }
        closed.push(lowercase_cyrillic(ch));
    }
    closed
}

/// Whether `text` ends on `form` as a whole word, not as the end of a longer one.
fn ends_on_the_word(text: &str, form: &str) -> bool {
    text.strip_suffix(form)
        .is_some_and(|start| !start.chars().next_back().is_some_and(char::is_alphabetic))
}

const fn is_cyrillic(ch: char) -> bool {
    matches!(ch, '\u{0400}'..='\u{04FF}')
}

fn lowercase_cyrillic(ch: char) -> char {
    if is_cyrillic(ch) {
        ch.to_lowercase().next().unwrap_or(ch)
    } else {
        ch
    }
}

/// Whether a full stop is a decimal point rather than the end of a thought, as in "9.5/10"
/// and "1.6 patch". Not covered by [`continues_a_word`]: a numeral can be a capital as well,
/// as "Ⅷ" is, which that would read as the next sentence starting.
fn continues_a_number(text: &str, at: usize) -> bool {
    let before = text[..at].chars().next_back().is_some_and(char::is_numeric);
    let after = text[at + 1..].chars().next().is_some_and(char::is_numeric);
    before && after
}

/// Inside a word or number ("example.com", "v1.2b") rather than between sentences typed without
/// a space ("great game.Would recommend"): a capital straight after the stop is the second
/// kind. After a space only an ellipsis ([`trails_off`]) continues. A tag after the stop is skipped.
fn continues_a_word(text: &str, at: usize) -> bool {
    let rest = past_markup(text, at + 1);
    let mut before = text[..at].chars().rev();
    let glued = rest.len() == rest.trim_start().len();
    // A lowercase word after a stop and a space starts a sentence, or every reviewer who skips
    // shift would be one claim.
    if !glued {
        return before.next() == Some('.') && trails_off(rest);
    }
    // A single letter before the stop is an initial, and the capital after it is the next
    // one: "z.B.", "P.S.", "U.S.A." are one word each.
    let an_initial = before.next().is_some_and(char::is_alphabetic)
        && before.next().is_none_or(|ch| !ch.is_alphabetic());
    an_initial || rest.chars().next().is_some_and(|next| !next.is_uppercase())
}

/// Whether what follows an ellipsis carries the sentence on: a lowercase word or a number ("it
/// cost me... 60 dollars"). A capital is the next sentence, and a line break still ends the
/// line.
fn trails_off(rest: &str) -> bool {
    rest.trim_start()
        .chars()
        .next()
        .is_some_and(|next| next.is_lowercase() || next.is_numeric())
}

fn past_markup(text: &str, mut at: usize) -> &str {
    while text[at..].starts_with('[')
        && let Some((after, _)) = markup_at(text, at)
    {
        at = after;
    }
    &text[at..]
}

/// Weight in Latin characters or their equivalent. Markup weighs nothing: `[h1]Cons[/h1]` says
/// what "Cons" does.
fn weight(piece: &str) -> usize {
    let mut total = 0;
    let mut at = 0;
    while at < piece.len() {
        let ch = piece[at..].chars().next().unwrap_or('\0');
        if ch == '['
            && let Some((after, _)) = markup_at(piece, at)
        {
            at = after;
            continue;
        }
        total += if writes_without_spaces(ch) {
            DENSE_CHARACTER
        } else {
            1
        };
        at += ch.len_utf8();
    }
    total
}

#[must_use]
pub const fn writes_without_spaces(ch: char) -> bool {
    matches!(ch as u32,
        0x3040..=0x30FF   // Hiragana and Katakana
        | 0x3400..=0x4DBF // CJK unified ideographs, extension A
        | 0x4E00..=0x9FFF // CJK unified ideographs
        | 0xAC00..=0xD7AF // Hangul syllables
        | 0xF900..=0xFAFF // CJK compatibility ideographs
    )
}

/// Joins forward, since a short opener is nearly always a verdict on what follows ("Yes. Buy it
/// while it is on sale"). Backward for a short answer after a question, an emoticon and a short
/// last piece.
fn join_the_fragments(text: &str, pieces: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(pieces.len());
    let mut held: Option<(usize, usize)> = None;
    // Where the heading inside `held` ends, while it holds one. A heading whose line runs on
    // after a short first sentence is kept until the sentence that says something: "Parts I
    // liked:" over "- Art. Blasphemous is truly unique." A short item ending its line is whole.
    let mut heading_ends: Option<usize> = None;

    for (from, to) in pieces {
        let piece = text[from..to].trim();
        let answers = held.is_none()
            && joined
                .last()
                .is_some_and(|&(_, end)| asks_a_question(&text[..end]))
            && weight(piece) <= SHORT_ANSWER;
        if (answers || is_an_emoticon(piece))
            && let Some(last) = joined.last_mut()
            && held.is_none()
        {
            last.1 = to;
            continue;
        }

        let (from, to) = match held.take() {
            Some((earlier, _)) => (earlier, to),
            None => (from, to),
        };
        let piece = text[from..to].trim();
        // A piece ending in a colon introduces the next one rather than saying anything itself.
        // Read without its markup, since a reviewer who bolds a heading closes the tag after
        // the colon.
        let written = without_markup(piece);
        let introduces =
            written.trim_end().ends_with([':', '\u{FF1A}']) || ends_on_a_list_marker(&written);
        if introduces {
            heading_ends = Some(to);
            held = Some((from, to));
        } else if weight(piece) < MIN_CLAIM_WEIGHT
            || heading_ends.is_some_and(|end| {
                weight(text[end..to].trim()) < MIN_CLAIM_WEIGHT && !ends_its_line(text, to)
            })
        {
            held = Some((from, to));
        } else {
            heading_ends = None;
            joined.push((from, to));
        }
    }

    if let Some((from, to)) = held {
        match joined.last_mut() {
            Some(last) => last.1 = to,
            None => joined.push((from, to)),
        }
    }

    joined
}

/// Whether a piece ended its line. The boundary runs out over whitespace, so a line break there
/// belongs to the piece.
fn ends_its_line(text: &str, to: usize) -> bool {
    to == text.len()
        || text[..to]
            .trim_end_matches([' ', '\t', '\u{3000}'])
            .ends_with(['\n', '\r'])
}

fn asks_a_question(so_far: &str) -> bool {
    so_far.trim_end().ends_with(['?', '\u{FF1F}'])
}

/// One letter at most, and never a letter alone: "D:" is an emoticon, "ok" a verdict, and "A"
/// after a full stop starts a sentence. "xD" is the one two-letter exception. A bracket opened
/// before a letter and not closed is an aside: "(Я" in "(Я ненавижу свою жизнь)".
fn is_an_emoticon(token: &str) -> bool {
    let length = token.chars().count();
    let letters = token.chars().filter(|ch| ch.is_alphanumeric()).count();
    let mut chars = token.chars();
    let opens_an_aside = chars
        .next()
        .is_some_and(|ch| matches!(ch, '(' | '\u{FF08}'))
        && chars.next().is_some_and(char::is_alphabetic)
        && !token.contains([')', '\u{FF09}']);
    (1..=4).contains(&length)
        && !opens_an_aside
        && ((letters <= 1 && letters < length) || token.eq_ignore_ascii_case("xd"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_that_opens_inside_a_span_and_closes_outside_it_does_not_walk_off_the_end() {
        // A piece beginning on a tag whose closing bracket is past the piece's end would step
        // the start beyond the end.
        let text = "A point. [spoiler]the rest of the review]";
        let opens = text.find('[').unwrap();
        let cut = tidied(text, opens, opens + 3).unwrap();
        assert!(
            cut.start >= opens && cut.end <= opens + 3,
            "a span must stay inside itself, got {cut:?}"
        );

        let whole = tidied(text, opens, text.len()).unwrap();
        assert!(
            whole.start > opens,
            "a tag that closes inside the span is still stepped over"
        );
    }

    #[test]
    fn a_review_about_three_things_is_three_claims() {
        let claims = split(
            "Looks incredible. Runs like a slideshow on my machine. The story is the best in the series.",
        );
        assert_eq!(claims.len(), 3);
        assert_eq!(claims[0], "Looks incredible.");
        assert!(claims[2].starts_with("The story"));
    }

    #[test]
    fn a_score_is_not_a_sentence_boundary() {
        assert_eq!(
            split("Solid 9.5 out of 10 for the soundtrack alone."),
            vec!["Solid 9.5 out of 10 for the soundtrack alone."]
        );
    }

    #[test]
    fn full_width_stops_split_where_there_are_no_spaces() {
        let claims = split(
            "\u{753B}\u{9762}\u{304C}\u{7DBA}\u{9E97}\u{3067}\u{3059}\u{3002}\u{3067}\u{3082}\u{5024}\u{6BB5}\u{304C}\u{9AD8}\u{3059}\u{304E}\u{307E}\u{3059}\u{3002}",
        );
        assert_eq!(claims.len(), 2);
    }

    #[test]
    fn a_trailing_verdict_joins_what_it_qualifies() {
        // "Buy it." on its own is not a point about anything. Attached, it is the verdict on
        // the point before it.
        let claims = split("The combat finally feels weighty and fast. Buy it.");
        assert_eq!(claims.len(), 1);
    }

    #[test]
    fn an_opening_fragment_joins_what_follows_it() {
        let claims = split("Yes. It is worth every penny at full price.");
        assert_eq!(claims, vec!["Yes. It is worth every penny at full price."]);
    }

    #[test]
    fn one_long_sentence_is_one_claim() {
        let claims =
            split("i played this for six hundred hours and i still have no idea what is going on");
        assert_eq!(claims.len(), 1);
    }

    #[test]
    fn newlines_end_a_point_even_without_punctuation() {
        let claims = split("Pros\nThe driving model is superb\nCons\nThe menus are a disaster");
        assert_eq!(claims.len(), 2);
        assert!(claims[0].contains("driving model"));
    }

    #[test]
    fn runs_of_punctuation_are_one_boundary() {
        let claims = split("Wait... what?! The ending was cut out of the retail release.");
        assert_eq!(claims.len(), 2);
    }

    #[test]
    fn an_abbreviation_does_not_end_a_point() {
        let claims = split(
            "Bring a friend, e.g. someone who likes being shouted at, and it is a great time.",
        );
        assert_eq!(claims.len(), 1);
    }

    #[test]
    fn text_with_nothing_in_it_makes_no_claims() {
        assert_eq!(
            split("   \n\n  "),
            <[std::borrow::Cow<'_, str>; 0]>::default()
        );
        assert_eq!(split(""), <[std::borrow::Cow<'_, str>; 0]>::default());
    }

    #[test]
    fn a_bullet_is_not_part_of_the_point_it_introduces() {
        let claims = split("- The tutorial explains nothing at all\n- The interface is a mess");
        assert_eq!(claims.len(), 2);
        assert!(claims[0].starts_with("The tutorial"), "got {:?}", claims[0]);
        assert!(
            claims[1].starts_with("The interface"),
            "got {:?}",
            claims[1]
        );
    }

    #[test]
    fn trailing_dashes_used_as_a_divider_are_not_part_of_the_claim() {
        let claims = split("The translation is full of mistakes, --\nEverything else is fine.");
        assert_eq!(claims[0], "The translation is full of mistakes");
    }

    #[test]
    fn a_heading_belongs_to_what_it_introduces() {
        let claims = split("Spoiler about the endgame:\nThe last chapter undoes the whole story.");
        assert_eq!(claims.len(), 1, "got {claims:?}");
        assert!(claims[0].contains("last chapter"));
    }

    #[test]
    fn a_sentence_inside_a_quotation_is_not_the_reviewers_own() {
        let claims = split(
            "The devs keep saying \"we hear you. we are working on it.\" and nothing changes.",
        );
        assert_eq!(claims.len(), 1, "got {claims:?}");
    }

    #[test]
    fn a_row_of_dashes_is_a_divider_rather_than_a_claim() {
        let claims = split("Great game.\n-----\nWould buy again at that price honestly.");
        assert!(
            claims
                .iter()
                .all(|claim| !claim.chars().all(|ch| ch == '-')),
            "got {claims:?}"
        );
    }

    #[test]
    fn steam_markup_is_not_something_anybody_said() {
        let claims = split("[b]Great[/b] combat and [i]awful[/i] menus throughout the game.");
        assert_eq!(claims.len(), 1);
        assert_eq!(
            claims[0],
            "Great combat and awful menus throughout the game."
        );
    }

    #[test]
    fn a_heading_tag_starts_a_new_point() {
        let claims = split(
            "[h3]Combat[/h3]\nThe parrying is the best in years.\n[h3]Sound[/h3]\nMuffled and thin.",
        );
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(claims[0].contains("parrying"), "got {:?}", claims[0]);
        assert!(claims[1].contains("Muffled"), "got {:?}", claims[1]);
        assert!(claims.iter().all(|claim| !claim.contains("[h3]")));
    }

    #[test]
    fn a_template_is_the_boxes_the_reviewer_ticked() {
        let claims = split(
            "{ Graphics }\n\u{2610} You forget what reality is\n\u{2611} Beautiful\n\u{2610} Good\n\u{2610} MS-DOS\n{ Gameplay }\n\u{2610} Very good\n\u{2611} Good\n\u{2610} Mehh\n",
        );
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(claims[0].contains("Graphics"), "got {:?}", claims[0]);
        assert!(claims[0].contains("Beautiful"), "got {:?}", claims[0]);
        assert!(
            !claims[0].contains("MS-DOS"),
            "an option nobody ticked is not a claim: {:?}",
            claims[0]
        );
        assert!(claims[1].contains("Gameplay"), "got {:?}", claims[1]);
    }

    /// The heading supplies the polarity, so every answer under it needs it, not only the first
    /// tick.
    #[test]
    fn a_heading_belongs_to_every_box_ticked_under_it() {
        let claims = split(
            "Recommended for:\n\u{2610} Kids\n\u{2611} Teens\n\u{2611} Adults\n\u{2611} Grandma\n",
        );
        assert_eq!(claims.len(), 3, "got {claims:?}");
        for (claim, who) in claims.iter().zip(["Teens", "Adults", "Grandma"]) {
            assert!(
                claim.contains("Recommended for:") && claim.contains(who),
                "an answer lost the heading that says what it answers: {claim:?}"
            );
        }
        assert!(
            !claims[2].contains("Teens"),
            "a claim carries one answer, not the ones already asked: {:?}",
            claims[2]
        );
        assert!(
            !claims.iter().any(|claim| claim.contains("Kids")),
            "an option nobody ticked is not a claim: {claims:?}"
        );
    }

    /// A template's group ends where prose starts again. Without that the heading would go on
    /// annotating boxes it has nothing to do with, several sections further down.
    #[test]
    fn prose_after_a_group_ends_it_rather_than_joining_it() {
        let claims =
            split("Audience\n\u{2611} Teens\nThe combat is superb.\nSound\n\u{2611} Excellent\n");
        assert_eq!(claims.len(), 3, "got {claims:?}");
        assert!(claims[1].contains("combat"), "got {:?}", claims[1]);
        assert!(
            claims[2].contains("Sound") && !claims[2].contains("Audience"),
            "the second group took the first group's heading: {:?}",
            claims[2]
        );
    }

    /// One predicate for every door a stored claim comes back through, so the gold draw, gold
    /// ingest and training export cannot drift apart.
    #[test]
    fn what_is_not_a_claim_is_the_same_question_wherever_it_is_asked() {
        for nothing in [
            "\u{2610} Worth the price",
            "\u{1F532} You can run it on a microwave",
            ".",
            "\u{2665}\u{2665}\u{2665}\u{2665}",
            "!!!",
            "q",
        ] {
            assert!(
                is_not_a_claim(nothing),
                "{nothing:?} would be put in front of a labeller"
            );
        }
        for something in [
            "\u{2611} Worth the price",
            "9/10",
            "\u{597D}",
            "The combat is superb.",
        ] {
            assert!(
                !is_not_a_claim(something),
                "{something:?} is a claim and was refused"
            );
        }
    }

    /// Digits stay: "9/10" is a verdict and "666" is a Chinese reviewer calling the game
    /// excellent.
    #[test]
    fn a_piece_with_no_word_and_no_number_in_it_is_not_a_claim() {
        for nothing in [".", "...", ":)", "==================", "~", ",.,.,."] {
            assert!(
                split(nothing).is_empty(),
                "{nothing:?} was handed back as a claim"
            );
        }
        for drawn in [
            "( \u{361}\u{00B0} \u{35C}\u{0296} \u{361}\u{00B0})",
            "\u{00AF}\\_/\u{00AF}",
        ] {
            assert!(
                split(drawn).is_empty(),
                "a face with one letter buried in it was handed back as a claim: {drawn:?}"
            );
        }
        // Where the punctuation falls is not what makes something a claim, and punctuation does
        // not outvote words.
        for loud in [
            "It is GREAT !!!!!!!!!!!!!!!!!!",
            "Bestes Spiel!!!!!!!!!!!!!!",
        ] {
            assert_eq!(
                split(loud).len(),
                1,
                "enthusiasm was counted as a drawing: {loud:?}"
            );
        }
        for short in ["5/5", "o.k.", "N/A", "10/10"] {
            assert_eq!(
                split(short).len(),
                1,
                "{short:?} is a verdict and was thrown away for having a dot in the middle"
            );
        }
        for something in ["9/10", "666", "good", "\u{597D}", "\u{597D}\u{73A9}"] {
            assert_eq!(
                split(something).len(),
                1,
                "{something:?} says something and was dropped"
            );
        }
    }

    /// A censored word inside a sentence leaves the sentence.
    #[test]
    fn a_claim_that_is_only_censorship_is_not_a_claim() {
        assert_eq!(
            split("\u{2665}\u{2665}\u{2665}\u{2665}"),
            <[std::borrow::Cow<'_, str>; 0]>::default()
        );
        assert_eq!(
            split("\u{2665}\u{2665}\u{2665}\u{2665}!"),
            <[std::borrow::Cow<'_, str>; 0]>::default()
        );
        assert_eq!(
            split("This game is \u{2665}\u{2665}\u{2665}\u{2665} good.").len(),
            1,
            "a censored word does not delete the sentence around it"
        );
    }

    /// The commonest template uses square buttons and heavy checks, not the typographic ballot
    /// boxes.
    #[test]
    fn a_template_drawn_with_square_buttons_is_still_a_template() {
        let claims = split(
            "~ DIFFICULTY ~\n\u{1F532} Easy\n\u{2611}\u{FE0F} Normal\n\u{1F532} Dark Souls\n\
             ~ PRICE ~\n\u{1F532} Free\n\u{2705} Could be cheaper\n\u{1F532} Overpriced\n",
        );
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(
            claims[0].contains("DIFFICULTY") && claims[0].contains("Normal"),
            "got {:?}",
            claims[0]
        );
        assert!(
            claims[1].contains("PRICE") && claims[1].contains("Could be cheaper"),
            "got {:?}",
            claims[1]
        );
        assert!(
            !claims.iter().any(|claim| claim.contains("Dark Souls")),
            "a button nobody pressed is not a claim: {claims:?}"
        );
    }

    /// A score drawn as a bar of filled and empty marks is not a column of options.
    #[test]
    fn a_bar_drawn_out_of_boxes_is_a_score_rather_than_a_column_of_options() {
        let claims = split(
            "Graphics\n\u{1F533}\u{1F533}\u{1F533}\u{1F533}\u{1F532}\u{1F532} 8/10\n\
             Sound\n\u{1F533}\u{1F533}\u{1F533}\u{1F532}\u{1F532}\u{1F532} 6/10\n\
             Story\n\u{1F533}\u{1F533}\u{1F533}\u{1F533}\u{1F533}\u{1F532} 9/10\n",
        );
        for score in ["8/10", "6/10", "9/10"] {
            assert!(
                claims.iter().any(|claim| claim.contains(score)),
                "a score drawn as a bar was deleted as an option nobody chose: {claims:?}"
            );
        }
    }

    /// A cross is a rejection in a template and a complaint in a fault list, so it stays
    /// ordinary text.
    #[test]
    fn a_cross_is_not_read_as_a_rejected_option() {
        let claims =
            split("\u{2705} Great graphics\n\u{274C} Terrible performance\n\u{2705} Fun combat\n");
        assert!(
            claims
                .iter()
                .any(|claim| claim.contains("Terrible performance")),
            "a listed fault was deleted as though nobody had chosen it: {claims:?}"
        );
    }

    /// Recognising a template is still the blank boxes' work, since nobody writes one by
    /// accident.
    #[test]
    fn a_template_filled_in_with_an_x_is_still_filled_in() {
        let claims = split(
            "Audience\n\u{2610} Kids\nx Everyone\n\u{2610} Veterans\nSound\n\u{2610} Tinny\nX Superb\n\u{2610} Deafening\n",
        );
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(claims[0].contains("Everyone"), "got {:?}", claims[0]);
        assert!(claims[1].contains("Superb"), "got {:?}", claims[1]);
        assert!(
            !claims.iter().any(|claim| claim.contains("Veterans")),
            "got {claims:?}"
        );
    }

    #[test]
    fn a_drawing_is_one_claim_rather_than_one_per_line() {
        let claims = split(
            "Best game ever.\n( \u{0361}\u{00B0} \u{035C}\u{0296} \u{0361}\u{00B0})\n/|\\ /|\\\n_/ \\_\n| |\nBuy it now.",
        );
        assert!(claims.len() <= 2, "got {claims:?}");
        assert!(
            claims.iter().any(|claim| claim.contains("Best game")),
            "got {claims:?}"
        );
    }

    #[test]
    fn an_ordinary_review_is_not_a_template() {
        // Two lines of punctuation is a shrug and a face, not somebody drawing, and a review
        // with no boxes in it must go through the ordinary path untouched.
        let claims = split(
            "The combat is superb.\n:)\n\u{00AF}\\_(\u{30C4})_/\u{00AF}\nThe menus are a disaster.",
        );
        assert!(claims.len() >= 2, "got {claims:?}");
        assert!(claims[0].contains("combat"), "got {:?}", claims[0]);
    }

    #[test]
    fn a_bold_heading_before_a_list_belongs_to_its_first_item() {
        let claims = split(
            "[b][u]The Good[/u][/b]:\n[list]\n[*]Mission variety keeps every run fresh.\n[*]The sound design is superb.\n[/list]",
        );
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(claims[0].starts_with("The Good:"), "got {:?}", claims[0]);
        assert!(claims[0].contains("Mission variety"), "got {:?}", claims[0]);
        assert!(claims[1].starts_with("The sound"), "got {:?}", claims[1]);
    }

    #[test]
    fn a_heading_glued_to_a_sentence_end_is_still_a_heading() {
        let claims = split(
            "[h3]Combat[/h3]The parrying is the best in years.[h3]Sound[/h3]Muffled and thin.",
        );
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(claims[1].starts_with("Sound"), "got {:?}", claims[1]);
    }

    #[test]
    fn a_heading_tag_opened_mid_sentence_is_emphasis() {
        assert_eq!(
            split("The biggest improvement might be [h1]EVERYONE WALK FAST[/h1], really nice"),
            vec!["The biggest improvement might be EVERYONE WALK FAST, really nice"]
        );
        let claims = split(
            "\u{91CD}\u{5934}\u{620F}\u{6765}\u{4E86}\u{FF1A}[h2] \u{6574}\u{4E2A}UI\u{8BBE}\u{8BA1} [/h2]\u{FF0C}\u{5C24}\u{5176}\u{662F}\u{5546}\u{5E97}\u{754C}\u{9762}\u{5B9E}\u{5728}\u{592A}\u{4E71}\u{4E86}",
        );
        assert_eq!(claims.len(), 1, "got {claims:?}");
    }

    #[test]
    fn a_heading_after_a_list_opens_its_own_line() {
        let claims = split(
            "[list][*]Runs well on old hardware[*]Looks great at night[/list][h1]Cons[/h1]\nThe menus are a disaster.",
        );
        assert_eq!(claims.len(), 3, "got {claims:?}");
        assert!(claims[2].starts_with("Cons"), "got {:?}", claims[2]);
        assert!(claims[2].contains("menus"), "got {:?}", claims[2]);
    }

    #[test]
    fn a_list_of_short_parts_is_a_point_per_part() {
        let claims = split("Stunning visual, calm music, epic story");
        assert_eq!(claims.len(), 3, "got {claims:?}");
        assert_eq!(claims[1], "calm music");
        let claims = split(
            "\u{753B}\u{9762}\u{7F8E}\u{3057}\u{3044}\u{3001}\u{97F3}\u{697D}\u{6700}\u{9AD8}\u{3001}\u{7269}\u{8A9E}\u{6DF1}\u{3044}",
        );
        assert_eq!(claims.len(), 3, "got {claims:?}");
    }

    /// Cases the list rule must not cut: an adverb set off by commas, a verdict of three
    /// adjectives, a list whose one adjective belongs to every noun.
    #[test]
    fn a_list_whose_parts_are_single_words_is_one_point() {
        for text in [
            "The gameplay, however, is rudimentary.",
            "Strepitoso, immenso, coinvolgente!",
            "Amazing story, soundtrack, gameplay.",
            "Gameplay: cadere, imparare, rialzarsi",
        ] {
            assert_eq!(split(text), vec![text], "cut into single words");
        }
    }

    #[test]
    fn a_clause_set_off_by_commas_is_not_a_list() {
        assert_eq!(
            split("The combat, which took a while to click, is superb").len(),
            1
        );
        assert_eq!(
            split("Runs well on my machine, looks great at night, and the story kept me going until three in the morning").len(),
            1
        );
    }

    #[test]
    fn a_short_answer_belongs_to_its_question() {
        assert_eq!(
            split("Want to see your objectives? Top left of the screen."),
            vec!["Want to see your objectives? Top left of the screen."]
        );
        let claims = split("Is this Frost Punk? No. Is this a phenomenal game? Yes.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert_eq!(claims[0], "Is this Frost Punk? No.");
    }

    #[test]
    fn a_long_sentence_after_a_question_is_its_own_point() {
        let claims = split(
            "Is the story any good? The writing is sharp for the first ten hours and falls apart after that.",
        );
        assert_eq!(claims.len(), 2, "got {claims:?}");
    }

    #[test]
    fn an_emoticon_colours_the_sentence_before_it() {
        let claims = split("Great fun with friends. :D If you like Vermintide you will like this.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert_eq!(claims[0], "Great fun with friends. :D");
        assert!(claims[1].starts_with("If you"), "got {:?}", claims[1]);
    }

    #[test]
    fn a_line_ending_on_a_comma_continues_on_the_next() {
        let claims = split(
            "\u{7D4C}\u{6E08}\u{306F}\u{3068}\u{3066}\u{3082}\u{53B3}\u{3057}\u{304F}\u{3001}\n\u{5E8F}\u{76E4}\u{306F}\u{91D1}\u{304C}\u{5168}\u{304F}\u{8DB3}\u{308A}\u{306A}\u{3044}",
        );
        assert_eq!(claims.len(), 1, "got {claims:?}");
        let claims = split(
            "The economy is brutal at the start,\nand the tutorial never explains why.\nThe art is lovely though.",
        );
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(claims[0].contains("tutorial"), "got {:?}", claims[0]);
    }

    #[test]
    fn an_edition_is_an_abbreviation() {
        assert_eq!(
            split("Since I've been playing the Def. Editions for a while, the changes stand out.")
                .len(),
            1
        );
    }

    #[test]
    fn a_list_of_points_is_a_list_of_claims() {
        let claims =
            split("[list][*]The interface is unusable[*]The tutorial explains nothing[/list]");
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(claims[0].contains("interface"));
        assert!(claims[1].contains("tutorial"));
    }

    #[test]
    fn a_span_names_the_words_and_not_the_markup_around_them() {
        let text = "[list][*]The interface is unusable[*]The tutorial explains nothing[/list]";
        let spans: Vec<&str> = spans(text).into_iter().map(|at| &text[at]).collect();
        assert_eq!(
            spans,
            vec!["The interface is unusable", "The tutorial explains nothing"]
        );
        // A span recorded before the tags were trimmed comes to the same words.
        assert_eq!(tidied(text, 6, 34), Some(9..34));
        assert_eq!(tidied(text, 34, text.len()), Some(37..66));
        assert_eq!(tidied("[b]1. [i]Point[/i][/b]", 0, 22), Some(9..14));
    }

    #[test]
    fn a_score_in_brackets_is_a_claim_rather_than_markup() {
        let claims = split("[10/10] would freeze to death again in this wonderful city builder.");
        assert!(claims[0].contains("10/10"), "got {claims:?}");
    }

    #[test]
    fn a_web_address_is_not_two_thoughts() {
        let claims =
            split("Compare the charts at https://example.com/a?b=1&c=2 before you buy it.");
        assert_eq!(claims.len(), 1, "got {claims:?}");
    }

    #[test]
    fn a_semicolon_joins_rather_than_ends() {
        let claims = split("It is not just a game; it is an experience worth having twice.");
        assert_eq!(claims.len(), 1, "got {claims:?}");
    }

    #[test]
    fn a_numbered_list_is_numbered_points_rather_than_numbers_and_points() {
        let claims = split("1. The interface is unusable.\n2. The tutorial explains nothing.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(
            claims[0].starts_with("The interface"),
            "got {:?}",
            claims[0]
        );
        assert!(claims[1].starts_with("The tutorial"), "got {:?}", claims[1]);
    }

    /// The list marker stays with the point it introduces and does not strand on the heading.
    #[test]
    fn a_heading_over_a_numbered_list_keeps_the_first_point_rather_than_the_marker() {
        let claims =
            split("The Good\n1. Best graphics in any lego game ever.\n2. Combat is improved.");
        assert!(
            !claims
                .iter()
                .any(|claim| claim.trim() == "The Good 1." || claim.trim() == "The Good\n1."),
            "the heading was cut off wearing the list marker: {claims:?}"
        );
        assert!(
            claims[0].contains("The Good") && claims[0].contains("Best graphics"),
            "the heading did not keep the point it introduces: {claims:?}"
        );

        // The same review as it is actually written: reviewers mark a heading with a tag, and
        // the tag is what the list marker ends up stranded on.
        let tagged = split(
            "[h1] The Good [/h1]\n1. Best graphics in any lego gamer ever. Almost every \
             interior is covered in legos.",
        );
        assert!(
            tagged[0].contains("Best graphics"),
            "a tagged heading kept the marker and lost its point: {tagged:?}"
        );
    }

    /// "Parts I liked:" must not stand alone as a claim, nor keep only the bullet's topic word
    /// "Art.".
    #[test]
    fn a_heading_over_a_bullet_list_keeps_the_point_under_it_rather_than_its_topic_word() {
        let claims = split(
            "Parts I liked:\n- Art. Blasphemous is truly unique. The worlds look well designed.\n\
             - Boss fights. Every boss was unique.",
        );
        assert!(
            claims[0].contains("Parts I liked")
                && claims[0].contains("Blasphemous is truly unique"),
            "the heading did not keep the point under it: {claims:?}"
        );
        assert!(
            claims.iter().all(|claim| !claim.trim_end().ends_with('-')),
            "a bullet was run over as an emoticon: {claims:?}"
        );
        assert_eq!(
            claims[1].trim(),
            "The worlds look well designed.",
            "the sentence after the first point was pulled into it: {claims:?}"
        );

        // A one-word item on a line of its own is the whole item, and the line after it is
        // the next point rather than the rest of this one.
        let claims =
            split("Cons:\nAddicting\nSo far, additional addons make the experience better.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert_eq!(claims[0].trim(), "Cons:\nAddicting");
    }

    #[test]
    fn an_abbreviation_in_any_language_does_not_end_a_point() {
        assert_eq!(
            split("Es dauert ca. 40 Stunden bis zum Ende der Kampagne.").len(),
            1
        );
        assert_eq!(
            split("Roughly 40 hours, vs. 20 for the first one, which is generous.").len(),
            1
        );
        assert_eq!(
            split("Play with a friend, i.e. Someone patient, and it is a great time.").len(),
            1
        );
        assert_eq!(
            split("Manche Missionen dauern z.B. 40 Minuten ohne Speicherpunkt.").len(),
            1
        );
    }

    #[test]
    fn a_short_word_before_a_stop_is_still_a_sentence_ending() {
        let claims = split("The combat is genuinely fun. 10 out of 10 from me, no notes at all.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
    }

    #[test]
    fn a_reviewer_who_never_capitalises_still_writes_sentences() {
        // Three points from somebody who never touches the shift key stay three claims.
        let claims = split(
            "pretty great as a non-harry potter fan. the combat never gets old though. i look \
             forward to whatever they make next.",
        );
        assert_eq!(claims.len(), 3, "got {claims:?}");
    }

    #[test]
    fn an_ellipsis_trailing_into_a_lowercase_word_is_not_an_end() {
        let claims = split(
            "Overall the game nails Alien perfectly... the aesthetics, the execution, the atmosphere.",
        );
        assert_eq!(claims.len(), 1, "got {claims:?}");
        let claims =
            split("Enough about the values though... right? First off, it is about survival.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
    }

    #[test]
    fn an_ellipsis_trailing_into_a_number_is_not_an_end() {
        let claims = split(
            "И в общей сложности, ради всех DLC, мне потребуется потратить плюс минус... 12.150 \
             гривен?! В рублях это очень много!",
        );
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(claims[0].ends_with("12.150 гривен?!"), "got {claims:?}");
        let claims = split("It cost me... 60 dollars for the whole season. Not worth it at all.");
        assert!(claims[0].contains("60 dollars"), "got {claims:?}");
    }

    #[test]
    fn an_ellipsis_typed_as_one_character_trails_off_as_three_stops_do() {
        for review in [
            "It cost me\u{2026} 60 dollars for the whole season.",
            "Overall the game nails Alien perfectly\u{2026} the aesthetics, the execution.",
        ] {
            assert_eq!(split(review), vec![review]);
        }
        let claims = split("The campaign is short\u{2026} Then the multiplayer takes over.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
    }

    #[test]
    fn a_bracket_opened_before_a_word_after_a_stop_is_an_aside_and_not_a_face() {
        assert_eq!(
            split(
                "Если вам дорога ваша жизнь, то даже не пытайтесь закрыть эту игру на платину. (Я \
                 ненавижу свою жизнь)"
            ),
            vec![
                "Если вам дорога ваша жизнь, то даже не пытайтесь закрыть эту игру на платину.",
                "(Я ненавижу свою жизнь)"
            ]
        );
        let claims = split("Do not even try to get every achievement. (I hate my life)");
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(!is_an_emoticon("(I"));
        assert!(is_an_emoticon("(:"));
    }

    #[test]
    fn a_stop_before_a_closing_tag_still_ends_the_sentence() {
        let claims = split(
            "[b]Игра не шибко стабильная.[/b] Сразу бросаются в глаза, а точнее в уши, заикания \
             звука.",
        );
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert_eq!(claims[0], "Игра не шибко стабильная.");
        let claims = split("[b]It crashes a lot.[/b] The sound stutters every few minutes.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
    }

    #[test]
    fn dop_is_a_russian_abbreviation() {
        let claims = split(
            "Очень занимательная игра. Приятная графика, Большое разнообразие взаимодействий \
             между персонажами, Огромный выбор доп. контента.",
        );
        assert!(
            claims.iter().any(|claim| claim.contains("доп. контента")),
            "got {claims:?}"
        );
    }

    #[test]
    fn a_rule_drawn_with_a_letter_in_it_is_not_a_claim() {
        let claims = split(
            "══════ஜ۩۞۩ஜ══════\n[h2][b]Обзор игры \"Content Warning\"[/b] [/h2]\n══════ஜ۩۞۩ஜ══════\n\
             Веселая игра, интересно снимать как твоих друзей украл слизень.",
        );
        assert!(
            claims.iter().all(|claim| !claim.contains('ஜ')),
            "got {claims:?}"
        );
        for face in ["T_T", "Q_Q", "ஜ۩۞۩ஜ"] {
            assert!(
                split(face).is_empty(),
                "{face:?} was handed back as a claim"
            );
        }
        for kept in [
            "N/A",
            "o.k.",
            "5/5",
            "\u{597D} \u{597D}",
            "I hate it",
            "zzz",
        ] {
            assert_eq!(split(kept).len(), 1, "{kept:?} was dropped");
        }
    }

    #[test]
    fn an_abbreviation_before_a_lowercase_word_still_holds() {
        let claims = split("Takes approx. ten hours, and about 20 min. per run after that.");
        assert_eq!(claims.len(), 1, "got {claims:?}");
    }

    #[test]
    fn a_russian_abbreviation_does_not_end_a_point() {
        for review in [
            "Оптимизация ужасная, т.е. на слабом ПК игра даже не запустится.",
            "Не советую, т.к. разработчики давно забросили игру.",
            "Много мелких багов, напр. враги застревают в текстурах.",
            "В игре куча режимов, в т.ч. кооператив на четверых.",
        ] {
            assert_eq!(split(review), vec![review]);
        }
    }

    #[test]
    fn a_russian_abbreviation_holds_with_a_space_inside_it() {
        for review in [
            "Оптимизация ужасная, т. е. на слабом ПК игра даже не запустится.",
            "Не советую, т. к. разработчики давно забросили игру.",
            "В игре куча режимов, в т. ч. кооператив на четверых.",
            "Есть крафт, стройка, рыбалка и т. д. и всё это затягивает надолго.",
        ] {
            assert_eq!(split(review), vec![review]);
        }
    }

    #[test]
    fn a_russian_abbreviation_holds_in_capitals() {
        let review = "ВСЁ ЛАГАЕТ, Т.К. ДВИЖОК УСТАРЕЛ ЕЩЁ В ПРОШЛОМ ВЕКЕ.";
        assert_eq!(split(review), vec![review]);
        let review = "ВСЁ ЛАГАЕТ, Т. Е. ДВИЖОК УСТАРЕЛ ЕЩЁ В ПРОШЛОМ ВЕКЕ.";
        assert_eq!(split(review), vec![review]);
    }

    #[test]
    fn the_end_of_a_russian_list_ends_the_point_before_a_capital() {
        let claims =
            split("Есть крафт, стройка, рыбалка и т.д. Играть интересно первые часов двадцать.");
        assert_eq!(
            claims,
            vec![
                "Есть крафт, стройка, рыбалка и т.д.",
                "Играть интересно первые часов двадцать."
            ]
        );
        let claims =
            split("Есть крафт, стройка, рыбалка и т.п. Играть интересно первые часов двадцать.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
        let review = "Есть крафт, стройка и т.п. и всё это затягивает надолго.";
        assert_eq!(split(review), vec![review]);
        let review = "Есть крафт, стройка, рыбалка, охота и т.д.";
        assert_eq!(split(review), vec![review]);
        let review = "Есть крафт, стройка и тд и тп. и всё это затягивает надолго.";
        assert_eq!(split(review), vec![review]);
    }

    #[test]
    fn a_russian_unit_or_reference_holds_before_a_lowercase_word() {
        for review in [
            "Наиграл 200 ч. и ни разу не пожалел о покупке.",
            "Брал за 500 руб. на распродаже, за такие деньги отличная игра.",
            "Брал за 300 р. на распродаже, за такие деньги отличная игра.",
            "Тут больше 10 тыс. предметов и в каждом свои механики.",
            "Игра 2015 г. выпуска, но выглядит до сих пор отлично.",
            "Загрузка длится около 5 мин. и это просто издевательство.",
            "Багов много, см. обсуждения в сообществе, там всё расписано.",
            "Спасибо разработчикам и др. людям, которые помогали с переводом.",
        ] {
            assert_eq!(split(review), vec![review]);
        }
        let claims = split("Вышла в 2015 г. Выглядит до сих пор отлично, но бывают вылеты.");
        assert_eq!(
            claims,
            vec![
                "Вышла в 2015 г.",
                "Выглядит до сих пор отлично, но бывают вылеты."
            ]
        );
    }

    #[test]
    fn a_russian_word_that_ends_like_an_abbreviation_still_ends_a_point() {
        // "результат" ends on "т", and an initial after it looks like the second half of "т. е.".
        let claims = split("Главное тут результат. Е. Петров написал отличный сценарий.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
        assert!(!ends_on_the_word("мост.е", "т.е"));
        assert!(ends_on_the_word("сразу, т.е", "т.е"));
        assert!(ends_on_the_word("т.е", "т.е"));
        // Counting claims cannot tell where the cut fell, so the first stop is asked directly:
        // a word ending on "т" is no "т.", and "т. б." is no form at all.
        let text = "Главное тут результат. е. потом";
        assert!(!a_russian_abbreviation(text, text.find(". е").unwrap()));
        let text = "Взял т. б. и ушёл";
        assert!(!a_russian_abbreviation(text, text.find(". б").unwrap()));
        let claims = split("Лучшая игра года, вот. Купите её, не пожалеете ни разу.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
    }

    #[test]
    fn a_missing_space_after_a_stop_is_still_a_stop_before_a_capital() {
        let claims = split("Great little game.Would recommend to anyone who liked the first.");
        assert_eq!(claims.len(), 2, "got {claims:?}");
        let claims = split("Patch v1.2b broke the saves on example.com/forum, see there.");
        assert_eq!(claims.len(), 1, "got {claims:?}");
    }

    #[test]
    fn an_aside_in_brackets_does_not_end_the_sentence_around_it() {
        let claims = split("The campaign (which took me 40 hrs. and change) is the best part.");
        assert_eq!(claims.len(), 1, "got {claims:?}");
    }

    /// Reviews are full of non-breaking spaces, and stepping over one by a single byte lands
    /// in the middle of a character.
    #[test]
    fn a_multi_byte_space_before_a_boundary_does_not_panic() {
        let claims =
            split("The soundtrack is superb.\u{a0}The mixing is not. It sits far too low.");
        assert!(claims.len() >= 2, "got {claims:?}");
    }

    /// Every stored span is brought to its words before comparison. Taking numbering off only
    /// once leaves "2." on the front, and a label made on the claim joins nothing.
    #[test]
    fn a_span_brought_to_its_words_again_names_the_same_bytes() {
        for review in [
            "1. 2. The interface is unusable.",
            "1) 2) 3) The tutorial explains nothing at all.",
            "[b]1.[/b] 2. The sound design is superb.",
        ] {
            let cut = spans(review);
            assert!(!cut.is_empty(), "{review:?} made no claims");
            for span in cut {
                let start = u32::try_from(span.start).unwrap();
                let end = u32::try_from(span.end).unwrap();
                assert_eq!(
                    words_at(review, start, end),
                    Some((start, end)),
                    "{review:?} was cut at {:?}, and brought to its words again it moved",
                    &review[span]
                );
            }
        }
        assert_eq!(
            split("1. 2. The interface is unusable."),
            vec!["The interface is unusable."]
        );
    }

    /// A stop between two numerals is inside a number even when the second is also a capital,
    /// as a Roman numeral is, glued to a title.
    #[test]
    fn a_stop_between_two_numerals_stays_inside_the_number_when_the_second_is_a_capital() {
        let review = "The combat system in the original release of FFⅦ.Ⅷ is where the \
                      story finally finds its footing and the pacing picks up.";
        assert_eq!(split(review), vec![review]);
        assert_eq!(
            split(
                "The patch notes promised a fix for the crashes in version 2.The game still \
                 crashes on every single loading screen."
            ),
            vec![
                "The patch notes promised a fix for the crashes in version 2.",
                "The game still crashes on every single loading screen."
            ],
            "a numeral on one side only is the end of a sentence typed without a space"
        );
    }

    /// A digit straight after the mark is a number carrying on rather than a list. Taken for
    /// one, "9.5/10" comes back as "5/10" and "1:30" as "30".
    #[test]
    fn a_score_or_a_time_opening_a_point_keeps_its_first_digit() {
        assert_eq!(
            split("9.5/10 for the soundtrack alone."),
            vec!["9.5/10 for the soundtrack alone."]
        );
        assert_eq!(
            split("1:30 is all the campaign lasts, sadly."),
            vec!["1:30 is all the campaign lasts, sadly."]
        );
        assert_eq!(
            split("1. 5 reasons to play this every weekend."),
            vec!["5 reasons to play this every weekend."],
            "a list number followed by a space is still a list number"
        );
    }

    /// A bracket opened on a template's heading and closed at the end of an answer further down
    /// is not a tag. Read as one, it cuts the second answer back to the heading alone: a claim
    /// that ends before the one ahead of it does, inside it.
    #[test]
    fn a_bracket_closed_on_another_line_is_not_a_tag() {
        let review =
            "Graphics [b=x\n\u{2610} Ugly\n\u{2611} Fine\n\u{2611} Superb]\n\u{2610} Awful\n";
        let cut = spans(review);
        assert_eq!(cut.len(), 2, "got {cut:?}");
        assert!(
            cut[0].end < cut[1].end,
            "the second answer ends before the first: {cut:?}"
        );
        assert!(
            review[cut[1].clone()].contains("Superb"),
            "the second answer lost its answer: {:?}",
            &review[cut[1].clone()]
        );
    }

    #[test]
    fn every_claim_is_a_slice_of_what_went_in() {
        let review = "Great port. Runs at 4k60 on a 3060. Steam Deck verified too.";
        for claim in split(review) {
            assert!(review.contains(claim.as_ref()));
        }
    }

    #[test]
    fn a_full_stop_inside_brackets_or_a_quotation_ends_neither_the_aside_nor_the_sentence() {
        let aside = "The final boss is brutally unfair (especially in phase two. it summons \
                     adds forever) and I gave up on it after an hour of trying.";
        assert_eq!(split(aside), vec![aside]);
        let quoted = "My friend promised me \"it gets good after ten hours. trust me\" and \
                      it never did, not even after thirty of them.";
        assert_eq!(split(quoted), vec![quoted]);
    }

    #[test]
    fn a_declined_option_is_dropped_and_the_rest_of_the_form_kept() {
        assert_eq!(
            without_the_declined("Worth the price\n\u{2610} No\n\u{2611} Yes".to_owned()),
            "Worth the price\n\u{2611} Yes"
        );
    }

    #[test]
    fn a_span_that_runs_backwards_or_holds_no_words_names_nothing() {
        assert_eq!(tidied("A point.", 5, 2), None);
        assert_eq!(
            tidied("h\u{E9}llo", 2, 6),
            None,
            "it starts inside a character"
        );
        assert_eq!(
            tidied("h\u{E9}llo", 0, 2),
            None,
            "it ends inside a character"
        );
        assert_eq!(tidied("A point.", 3, 3), None);
        assert_eq!(tidied(" - , ", 0, 5), None);
    }

    #[test]
    fn a_list_marker_is_up_to_three_digits_or_letters_and_its_mark() {
        assert!(ends_on_a_list_marker("The Good\n12."));
        assert!(ends_on_a_list_marker("The Good\nb)"));
        assert!(!ends_on_a_list_marker("The Good\n1234."));
        assert!(!ends_on_a_list_marker("The Good\nabcd:"));
        assert!(!ends_on_a_list_marker("The Good\n."));
    }

    #[test]
    fn a_full_stop_straight_after_a_tag_still_ends_the_sentence() {
        assert_eq!(
            split("The story is [b]superb[/b]. The combat is dull and repetitive though."),
            vec![
                "The story is superb.",
                "The combat is dull and repetitive though."
            ]
        );
    }

    #[test]
    fn a_terminator_inside_a_tag_is_part_of_the_tag() {
        assert_eq!(
            split("The combat is good [url=store?page=2]and the story is great[/url] honestly."),
            vec!["The combat is good and the story is great honestly."]
        );
    }

    #[test]
    fn a_closed_aside_lets_the_sentence_after_it_end() {
        assert_eq!(
            split("The game (despite its bugs) is fun. The story is weak and too short."),
            vec![
                "The game (despite its bugs) is fun.",
                "The story is weak and too short."
            ]
        );
        assert_eq!(
            split(
                "The game \u{FF08}despite its bugs\u{FF09} is fun. The story is weak and too short."
            )
            .len(),
            2
        );
    }

    #[test]
    fn a_full_stop_inside_paired_quotation_marks_ends_the_quotation_only() {
        assert_eq!(
            split("He said \u{201C}It runs well. Trust me\u{201D} and he was wrong about it."),
            vec!["He said \u{201C}It runs well. Trust me\u{201D} and he was wrong about it."]
        );
        assert_eq!(
            split("\u{00AB}It runs well. Trust me,\u{00BB} he said. The combat is dull and slow."),
            vec![
                "\u{00AB}It runs well. Trust me,\u{00BB} he said.",
                "The combat is dull and slow."
            ]
        );
    }

    #[test]
    fn a_claim_is_the_text_as_the_reviewer_wrote_it_line_breaks_and_all() {
        let review = "The menus are slow,\r\nand the map is unreadable.";
        let claims = split(review);
        assert_eq!(claims, vec![review]);
        assert!(matches!(claims[0], std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn a_form_nobody_ticked_is_prose_with_its_options_dropped() {
        assert_eq!(
            split(
                "\u{2610} Bad\n\u{2610} Okay\n\u{2610} Good\nThe combat is dull and slow. The story is not much better either.\n"
            ),
            vec![
                "The combat is dull and slow.",
                "The story is not much better either."
            ]
        );
    }

    #[test]
    fn three_options_with_one_ticked_are_a_template() {
        assert_eq!(
            split("Graphics:\n\u{2610} Bad\n\u{2611} Good\n\u{2610} Great\n"),
            vec!["Graphics:\n\u{2611} Good"]
        );
    }

    #[test]
    fn a_drawn_line_in_a_template_heads_nothing_and_says_nothing() {
        let review = "Graphics:\n=====\n\u{2610} Bad\n\u{2611} Good\n=====\nAudio:\n\u{2610} Bad\n\u{2611} Good\n";
        let claims = claims_of(review);
        let said: Vec<&str> = claims.iter().map(|(_, claim)| claim.as_ref()).collect();
        assert_eq!(said, ["Graphics:\n\u{2611} Good", "Audio:\n\u{2611} Good"]);
        assert_eq!(claims[1].0.start, review.find("Audio").unwrap());
        assert!(is_a_drawn_line("  =====  "));
        assert!(!is_a_drawn_line("="), "one mark is a mark, not a line");
        assert!(!is_a_drawn_line("== 10/10 =="));
        assert!(!is_a_drawn_line("   "));
    }

    #[test]
    fn emoticons_after_a_full_stop_stay_with_the_sentence_they_follow() {
        assert_eq!(
            split("Great fun. :D :) If you like Vermintide you will like this one."),
            vec![
                "Great fun. :D :)",
                "If you like Vermintide you will like this one."
            ]
        );
    }

    #[test]
    fn an_emoticon_is_a_few_marks_with_one_letter_at_most_and_never_a_letter_alone() {
        for face in [":D", "<3", "^^", ":)", "xD", "D:"] {
            assert!(is_an_emoticon(face), "{face}");
        }
        for words in ["A", "ok", "ok!", "wow!", "", ":-) :-)"] {
            assert!(!is_an_emoticon(words), "{words}");
        }
    }

    #[test]
    fn a_heading_opened_after_a_line_ending_on_a_comma_is_still_a_heading() {
        assert_eq!(
            split("I liked the art and the music,\n[h1]Cons[/h1]\nThe menus are slow and ugly."),
            vec![
                "I liked the art and the music",
                "Cons\nThe menus are slow and ugly."
            ]
        );
    }

    #[test]
    fn empty_markup_between_a_question_and_its_answer_does_not_part_them() {
        assert_eq!(
            split(
                "Do you want to see your objectives?\n[b][/b]\nTop left.\nThe menus are a disaster to navigate."
            ),
            vec![
                "Do you want to see your objectives?\n\nTop left.",
                "The menus are a disaster to navigate."
            ]
        );
    }

    #[test]
    fn a_question_mark_inside_a_web_address_ends_nothing() {
        for review in [
            "Read https://example.com/news?id=7 for the full list of changes in this patch.",
            "Go to www.example.com/news?id=7 for the full list of changes in this patch.",
        ] {
            assert_eq!(split(review), vec![review]);
        }
    }

    #[test]
    fn the_number_of_a_list_item_is_not_a_sentence() {
        assert_eq!(
            split(
                "Is it worth buying at full price today?\n1. The interface is unusable and slow."
            ),
            vec![
                "Is it worth buying at full price today?",
                "The interface is unusable and slow."
            ]
        );
        assert_eq!(
            split("[h1]Cons[/h1]\n1. Too slow. The menus are a disaster to navigate."),
            vec![
                "Cons\n1. Too slow.",
                "The menus are a disaster to navigate."
            ]
        );
    }

    #[test]
    fn markup_weighs_nothing_and_a_character_of_a_dense_script_weighs_three() {
        assert_eq!(weight("Cons"), 4);
        assert_eq!(weight("[h1]Cons[/h1]"), 4);
        assert_eq!(weight("\u{753B}\u{9762}"), 2 * DENSE_CHARACTER);
        assert_eq!(weight(""), 0);
    }

    #[test]
    fn a_piece_of_exactly_the_least_weight_is_a_claim_of_its_own() {
        assert_eq!(weight("Fun as hell."), MIN_CLAIM_WEIGHT);
        assert_eq!(
            split("Fun as hell. The menus are a disaster to navigate."),
            vec!["Fun as hell.", "The menus are a disaster to navigate."]
        );
        assert_eq!(
            split("Pros:\nFun as hell. The menus are a disaster to navigate."),
            vec![
                "Pros:\nFun as hell.",
                "The menus are a disaster to navigate."
            ]
        );
    }

    #[test]
    fn a_review_of_only_a_face_has_no_claims() {
        assert_eq!(claims_of("(\u{256F}\u{00B0}\u{25A1}\u{00B0})"), []);
    }

    #[test]
    fn censor_marks_are_listed_by_character() {
        let marks = "\u{2665}";
        let text = format!("The story is {} boring. ünï{marks}", marks.repeat(4));
        assert_eq!(censored_runs(&text), [(13, 4), (29, 1)]);
        assert_eq!(censored_runs("No marks."), []);
    }

    #[test]
    fn a_censor_mark_stands_for_one_character_of_the_word_behind_it() {
        assert!(same_words(
            "It is \u{2665}\u{2665}\u{2665}\u{2665}.",
            "It is damn."
        ));
        assert!(same_words("It is damn.", "It is damn."));
        assert!(
            !same_words("It is \u{2665}\u{2665}.", "It is damn."),
            "too few marks"
        );
        assert!(!same_words(
            "It is \u{2665}\u{2665}\u{2665}\u{2665}.",
            "It is dam."
        ));
        assert!(
            !same_words("It is damn.", "It is darn."),
            "a plain character differs"
        );
        assert!(
            !same_words("It is damn", "It is damn."),
            "the plain text is longer"
        );
    }

    #[test]
    fn words_handed_out_without_markup_are_sought_in_order() {
        assert!(holds_words("[b]word[/b]. More.", 0, 12, "word."));
        assert!(!holds_words("[b]word[/b]. More.", 0, 12, "More."));
        assert!(
            !holds_words("[b]word[/b]. More.", 0, 40, "word."),
            "a span past the text holds nothing"
        );
        assert!(
            !holds_words("[i]A[/i] b.", 0, 11, "b. A"),
            "the words are in another order"
        );
        assert!(holds_words("[i]A[/i] b.", 0, 11, "A b."));
        assert!(
            !holds_words("[i]A[/i] b.", 11, 0, "A b."),
            "a span that ends before it starts holds nothing"
        );
    }

    #[test]
    fn a_censor_mark_handed_out_stands_for_any_one_character() {
        let marks = "\u{2665}".repeat(4);
        assert!(holds_words(
            "Damn [i]good[/i].",
            0,
            17,
            &format!("{marks} good.")
        ));
        assert!(!holds_words(
            "Damn [i]good[/i].",
            0,
            17,
            &format!("{marks} fine.")
        ));
    }

    #[test]
    fn a_span_inside_a_character_holds_no_words() {
        assert!(!holds_words("ünï good.", 1, 9, "nï good."));
        assert!(!holds_words("ünï good.", 0, 4, "ün"));
        assert!(holds_words("ünï good.", 0, 5, "ünï"));
    }

    #[test]
    fn an_empty_span_holds_no_claim() {
        assert!(!holds_words("Good.", 2, 2, ""));
        assert!(holds_words("Good.", 0, 1, "G"));
    }

    #[test]
    fn a_line_break_where_a_space_was_handed_out_holds_the_same_words() {
        assert!(holds_words("Great\ngame.", 0, 11, "Great game."));
        assert!(!holds_words("Great\ngame.", 0, 11, "Great gave."));
        assert!(
            !holds_words("Fun n Great", 0, 11, "Fun\n\n\nGreat"),
            "a word written into white space of the same length is a change"
        );
    }

    #[test]
    fn a_censor_mark_over_words_of_its_own_length_is_a_difference() {
        let marks = "\u{2665}".repeat(4);
        let words = "\u{6211}\u{662F}\u{50BB}\u{903C}";
        assert_eq!(words.len(), marks.len());
        assert!(!holds_words(words, 0, 12, &marks));
        assert!(holds_words(&marks, 0, 12, &marks));
    }

    #[test]
    fn the_first_words_of_a_claim_are_not_the_claim_alone() {
        let review = "Bugs everywhere and it crashes.";
        assert!(holds_words(review, 0, 31, "Bugs everywhere"));
        assert!(!holds_only_words(review, 0, 31, "Bugs everywhere"));
        assert!(holds_only_words(
            review,
            0,
            31,
            "Bugs everywhere and it crashes."
        ));
        assert!(holds_only_words(
            "[b]Bugs[/b] everywhere.",
            0,
            23,
            "Bugs everywhere."
        ));
        assert!(!holds_only_words(
            review,
            0,
            40,
            "Bugs everywhere and it crashes."
        ));
        assert!(!holds_only_words(
            review,
            0,
            31,
            "Bugs everywhere and it crashed."
        ));
    }
}
