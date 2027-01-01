//! Shortens an event that is too large to store and send whole.

use oga_domain::omitted_field;
use serde_json::Value;

pub(crate) const MAX_EVENT_BYTES: usize = 64 * 1024;

/// Ids, statuses and paths stay under this, so only prose, output and file
/// contents are ever shortened.
const MIN_SHORTENED_BYTES: usize = 1024;

const MARKER_BYTES: usize = 64;

/// What `_omitted` and a count take beside the name of a list.
const OMITTED_BYTES: usize = 32;

/// Cuts the middle out of the largest texts until the event fits. When that is
/// not enough, long lists lose their later items too.
pub(crate) fn shorten(payload: &mut Value) {
    let size = payload.to_string().len();
    if size <= MAX_EVENT_BYTES {
        return;
    }
    let mut sizes = Vec::new();
    each_long_text(payload, &mut |text| sizes.push(json_len(text)));
    let limit = text_limit(sizes, size - MAX_EVENT_BYTES);
    each_long_text(payload, &mut |text| {
        if json_len(text) > limit {
            *text = without_middle(text, limit);
        }
    });
    fit(payload, MAX_EVENT_BYTES);
}

/// Makes `value` take at most `budget` bytes. An object's small fields come
/// first, so an id, a status or an exit code outlives any list beside it. A
/// list that loses items leaves their number beside it.
fn fit(value: &mut Value, budget: usize) {
    if size(value) <= budget {
        return;
    }
    match value {
        Value::String(text) if budget > 2 * MARKER_BYTES => *text = without_middle(text, budget),
        Value::Array(items) => {
            let mut left = budget.saturating_sub(2);
            if let Some(first) = items.first_mut() {
                fit(first, left);
            }
            let kept = items
                .iter()
                .take_while(|item| {
                    let needed = size(item) + 1;
                    let fits = needed <= left;
                    left = left.saturating_sub(needed);
                    fits
                })
                .count();
            items.truncate(kept);
        }
        Value::Object(fields) => {
            let mut sizes: Vec<_> = fields
                .iter()
                .map(|(name, field)| (size(field), name.clone()))
                .collect();
            sizes.sort();
            let mut left = budget.saturating_sub(2);
            for (index, (_, name)) in sizes.iter().enumerate() {
                let share = left / (sizes.len() - index);
                let around = json_len(name) + 4;
                let field = fields.get_mut(name).expect("a listed field");
                let items = field.as_array().map_or(0, Vec::len);
                let count = if items > 0 {
                    2 * around + OMITTED_BYTES
                } else {
                    around
                };
                fit(field, share.saturating_sub(count));
                let omitted = items - field.as_array().map_or(0, Vec::len);
                let taken = size(field) + if omitted > 0 { count } else { around };
                if taken > left {
                    fields.remove(name);
                    continue;
                }
                left -= taken;
                if omitted > 0 {
                    fields.insert(omitted_field(name), omitted.into());
                }
            }
        }
        _ => {}
    }
}

fn size(value: &Value) -> usize {
    value.to_string().len()
}

fn each_long_text(value: &mut Value, visit: &mut impl FnMut(&mut String)) {
    match value {
        Value::String(text) if json_len(text) > MIN_SHORTENED_BYTES => visit(text),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| each_long_text(item, visit)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|field| each_long_text(field, visit)),
        _ => {}
    }
}

/// The largest size every text can keep while the texts together give up
/// `excess` bytes.
fn text_limit(mut sizes: Vec<usize>, excess: usize) -> usize {
    sizes.sort_unstable_by(|left, right| right.cmp(left));
    let mut largest = 0;
    for (index, size) in sizes.iter().enumerate() {
        largest += size;
        let limit = largest.saturating_sub(excess) / (index + 1);
        let next = sizes.get(index + 1).copied().unwrap_or(0);
        if limit > next {
            return limit.max(MIN_SHORTENED_BYTES);
        }
    }
    MIN_SHORTENED_BYTES
}

fn without_middle(text: &str, limit: usize) -> String {
    let half = (limit - MARKER_BYTES) / 2;
    let head_end = fitting(text.chars(), half);
    let tail_start = text.len() - fitting(text.chars().rev(), half);
    let (head, tail) = (&text[..head_end], &text[tail_start..]);
    // The app looks for this wording to say that a file's changes are shortened.
    format!(
        "{head}\n…[truncated: kept {} of {} bytes]\n{tail}",
        head.len() + tail.len(),
        text.len()
    )
}

/// The bytes of text covered by the leading characters that take at most
/// `limit` bytes in JSON.
fn fitting(characters: impl Iterator<Item = char>, limit: usize) -> usize {
    let mut encoded = 0;
    characters
        .take_while(|&character| {
            encoded += json_char_len(character);
            encoded <= limit
        })
        .map(char::len_utf8)
        .sum()
}

fn json_len(text: &str) -> usize {
    text.chars().map(json_char_len).sum()
}

fn json_char_len(character: char) -> usize {
    match character {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        '\0'..='\u{1f}' => 6,
        _ => character.len_utf8(),
    }
}
