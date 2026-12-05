//! graphql-js's suggestion machinery: `suggestionList` (lexical distance),
//! `naturalCompare`, `didYouMean` and `orList`.

use std::cmp::Ordering;

/// graphql-js `suggestionList`: the options close enough to `input`, closest
/// first, ties in natural order.
pub fn suggestion_list(input: &str, options: &[&str]) -> Vec<String> {
    let threshold = (input.encode_utf16().count() as f64 * 0.4).floor() as usize + 1;
    let input_lower: Vec<u16> = input.to_lowercase().encode_utf16().collect();
    // `optionsByDistance[option] = distance`: one entry per distinct option.
    let mut by_distance: Vec<(String, usize)> = Vec::new();
    for option in options {
        if let Some(d) = lexical_distance(input, &input_lower, option, threshold) {
            match by_distance.iter_mut().find(|(o, _)| o == option) {
                Some(entry) => entry.1 = d,
                None => by_distance.push((option.to_string(), d)),
            }
        }
    }
    by_distance.sort_by(|(a, da), (b, db)| da.cmp(db).then_with(|| natural_compare(a, b)));
    by_distance.into_iter().map(|(o, _)| o).collect()
}

/// graphql-js `LexicalDistance.measure` (Damerau-Levenshtein over lowercased
/// UTF-16 code units, giving up past `threshold`).
fn lexical_distance(
    input: &str,
    input_lower: &[u16],
    option: &str,
    threshold: usize,
) -> Option<usize> {
    if input == option {
        return Some(0);
    }
    let option_lower: Vec<u16> = option.to_lowercase().encode_utf16().collect();
    if input_lower == option_lower.as_slice() {
        return Some(1);
    }
    let (a, b): (&[u16], &[u16]) = if option_lower.len() < input_lower.len() {
        (input_lower, &option_lower)
    } else {
        (&option_lower, input_lower)
    };
    let (a_len, b_len) = (a.len(), b.len());
    if a_len - b_len > threshold {
        return None;
    }
    let mut rows = [
        vec![0usize; b_len + 1],
        vec![0usize; b_len + 1],
        vec![0usize; b_len + 1],
    ];
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a_len {
        let mut smallest = i;
        rows[i % 3][0] = i;
        for j in 1..=b_len {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let up = &rows[(i - 1) % 3];
            let mut cell = (up[j] + 1)
                .min(rows[i % 3][j - 1] + 1)
                .min(up[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                cell = cell.min(rows[(i - 2) % 3][j - 2] + 1);
            }
            if cell < smallest {
                smallest = cell;
            }
            rows[i % 3][j] = cell;
        }
        if smallest > threshold {
            return None;
        }
    }
    let distance = rows[a_len % 3][b_len];
    (distance <= threshold).then_some(distance)
}

/// graphql-js `naturalCompare`: digit runs compare as numbers.
pub fn natural_compare(a: &str, b: &str) -> Ordering {
    let a: Vec<u16> = a.encode_utf16().collect();
    let b: Vec<u16> = b.encode_utf16().collect();
    let digit = |c: Option<&u16>| c.copied().filter(|c| (48..=57).contains(c));
    let (mut ai, mut bi) = (0usize, 0usize);
    while ai < a.len() && bi < b.len() {
        let (ac, bc) = (a[ai], b[bi]);
        if digit(Some(&ac)).is_some() && digit(Some(&bc)).is_some() {
            let mut a_num: u64 = 0;
            let mut c = Some(ac);
            loop {
                ai += 1;
                a_num = a_num
                    .saturating_mul(10)
                    .saturating_add(u64::from(c.unwrap_or(48) - 48));
                c = digit(a.get(ai));
                if c.is_none() || a_num == 0 {
                    break;
                }
            }
            let mut b_num: u64 = 0;
            let mut c = Some(bc);
            loop {
                bi += 1;
                b_num = b_num
                    .saturating_mul(10)
                    .saturating_add(u64::from(c.unwrap_or(48) - 48));
                c = digit(b.get(bi));
                if c.is_none() || b_num == 0 {
                    break;
                }
            }
            match a_num.cmp(&b_num) {
                Ordering::Equal => {}
                o => return o,
            }
        } else {
            match ac.cmp(&bc) {
                Ordering::Equal => {}
                o => return o,
            }
            ai += 1;
            bi += 1;
        }
    }
    a.len().cmp(&b.len())
}

/// graphql-js `orList`.
pub fn or_list(items: &[String]) -> String {
    match items.len() {
        0 => String::new(),
        1 => items[0].clone(),
        2 => format!("{} or {}", items[0], items[1]),
        n => format!("{}, or {}", items[..n - 1].join(", "), items[n - 1]),
    }
}

thread_local! {
    static HIDDEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` with graphql-js `hideSuggestions` set: [`did_you_mean`] says
/// nothing. `f` is synchronous (validation, input coercion), so the flag
/// never outlives it on this thread.
pub fn with_hidden_suggestions<T>(hide: bool, f: impl FnOnce() -> T) -> T {
    let before = HIDDEN.with(|h| h.replace(hide));
    let out = f();
    HIDDEN.with(|h| h.set(before));
    out
}

/// graphql-js `didYouMean`: `""` without suggestions (or with
/// `hideSuggestions`), else `" Did you mean [sub ]"a", "b", or "c"?"` (at
/// most five).
pub fn did_you_mean(sub_message: Option<&str>, suggestions: &[String]) -> String {
    if suggestions.is_empty() || HIDDEN.with(|h| h.get()) {
        return String::new();
    }
    let mut message = String::from(" Did you mean ");
    if let Some(sub) = sub_message {
        message.push_str(sub);
        message.push(' ');
    }
    let quoted: Vec<String> = suggestions
        .iter()
        .take(5)
        .map(|s| format!("\"{s}\""))
        .collect();
    message.push_str(&or_list(&quoted));
    message.push('?');
    message
}
