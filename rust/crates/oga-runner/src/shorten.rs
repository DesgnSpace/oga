//! Shortens an event that is too large to store and send whole.

use serde_json::Value;

pub(crate) const MAX_EVENT_BYTES: usize = 64 * 1024;

/// Ids, statuses and paths stay under this, so only prose, output and file
/// contents are ever shortened.
const MIN_SHORTENED_BYTES: usize = 1024;

/// Room for the line that says how much of the text was kept.
const MARKER_BYTES: usize = 64;

/// Cuts the middle out of the largest texts until the event fits, leaving every
/// other value as it was.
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
