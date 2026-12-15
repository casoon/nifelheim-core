//! Fractional sort keys for the exchange view (ADR 0017).
//!
//! A key is a non-empty string of `a`..`z` that does not end in `a`; read as a base-26 fraction
//! (`a` is 0) it is a number in (0, 1). Lexicographic order is numeric order, and between any
//! two keys there is always another one, so a part inserted into the plot gets a key between its
//! neighbours and no neighbour is renamed. Lower case only: file names stay unambiguous on
//! case-insensitive file systems, and `_` (the separator in file names) sorts below `a`, so
//! `key_...` sorts like `key` itself. Keys are produced deterministically.

const BASE: u32 = 26;

fn digit(b: u8) -> u8 {
    b - b'a'
}

fn letter(d: u8) -> char {
    char::from(b'a' + d)
}

/// Whether `key` has the shape of a key.
pub fn is_valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key.bytes().all(|b| b.is_ascii_lowercase())
        && !key.ends_with('a')
}

fn midpoint(a: &[u8], b: Option<&[u8]>) -> Vec<u8> {
    if let Some(b) = b {
        // Common prefix, with `a` padded by zeros.
        let n = (0..b.len())
            .take_while(|&i| a.get(i).copied().unwrap_or(0) == b[i])
            .count();
        if n > 0 {
            let mut out = b[..n].to_vec();
            out.extend(midpoint(a.get(n..).unwrap_or(&[]), Some(&b[n..])));
            return out;
        }
    }
    let da = a.first().copied().unwrap_or(0);
    let db = b.map_or(BASE as u8, |b| b[0]);
    if db - da > 1 {
        return vec![(da + db).div_ceil(2)];
    }
    match b {
        Some(b) if b.len() > 1 => vec![b[0]],
        _ => {
            let mut out = vec![da];
            out.extend(midpoint(a.get(1..).unwrap_or(&[]), None));
            out
        }
    }
}

/// A key strictly between `a` and `b` (`None`: no lower or upper bound). `None` back if the
/// bounds are not valid keys or `a >= b`.
pub fn between(a: Option<&str>, b: Option<&str>) -> Option<String> {
    if a.is_some_and(|a| !is_valid_key(a)) || b.is_some_and(|b| !is_valid_key(b)) {
        return None;
    }
    if let (Some(a), Some(b)) = (a, b)
        && a >= b
    {
        return None;
    }
    let a: Vec<u8> = a
        .map(|a| a.bytes().map(digit).collect())
        .unwrap_or_default();
    let b: Option<Vec<u8>> = b.map(|b| b.bytes().map(digit).collect());
    let mid = midpoint(&a, b.as_deref());
    Some(mid.into_iter().map(letter).collect())
}

/// `n` evenly spread keys in ascending order, with room for insertions between them (the
/// distance between neighbours is at least four units of the last digit).
pub fn spread(n: usize) -> Vec<String> {
    if n == 0 {
        return Vec::new();
    }
    let mut width = 1u32;
    while u64::from(BASE).pow(width) < 4 * (n as u64 + 1) {
        width += 1;
    }
    let space = u64::from(BASE).pow(width);
    (1..=n as u64)
        .map(|i| {
            let mut v = i * space / (n as u64 + 1);
            let mut digits = vec![0u8; width as usize];
            for d in digits.iter_mut().rev() {
                *d = (v % u64::from(BASE)) as u8;
                v /= u64::from(BASE);
            }
            while digits.last() == Some(&0) {
                digits.pop();
            }
            digits.into_iter().map(letter).collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn between_is_strictly_between_and_valid() {
        let cases = [
            (None, None),
            (Some("m"), None),
            (None, Some("m")),
            (Some("m"), Some("n")),
            (Some("m"), Some("mb")),
            (Some("az"), Some("b")),
            (Some("y"), Some("z")),
            (Some("zz"), None),
            (None, Some("b")),
            (Some("mz"), Some("n")),
        ];
        for (a, b) in cases {
            let k = between(a, b).unwrap();
            assert!(is_valid_key(&k), "{a:?} {b:?} -> {k}");
            assert!(a.is_none_or(|a| a < k.as_str()), "{a:?} {b:?} -> {k}");
            assert!(b.is_none_or(|b| k.as_str() < b), "{a:?} {b:?} -> {k}");
        }
        assert_eq!(between(Some("n"), Some("m")), None);
        assert_eq!(between(Some("m"), Some("m")), None);
        assert_eq!(between(Some("ma"), None), None);
    }

    #[test]
    fn repeated_insertion_at_one_spot_never_runs_out() {
        // Always inserting right after the first key, and right before the last.
        let (lo, mut hi) = ("c".to_owned(), "d".to_owned());
        for _ in 0..200 {
            let k = between(Some(&lo), Some(&hi)).unwrap();
            assert!(lo < k && k < hi);
            hi = k;
        }
        let mut lo2 = "c".to_owned();
        for _ in 0..200 {
            let k = between(Some(&lo2), Some("d")).unwrap();
            assert!(lo2.as_str() < k.as_str() && k.as_str() < "d");
            lo2 = k;
        }
    }

    #[test]
    fn spread_is_ascending_distinct_valid_and_has_room() {
        for n in [1, 2, 3, 25, 26, 27, 500, 5000] {
            let keys = spread(n);
            assert_eq!(keys.len(), n);
            assert!(keys.iter().all(|k| is_valid_key(k)), "{n}");
            assert!(keys.windows(2).all(|w| w[0] < w[1]), "{n}");
            // Room: every neighbouring pair takes a new key between them.
            for w in keys.windows(2) {
                assert!(between(Some(&w[0]), Some(&w[1])).is_some());
            }
            assert!(keys.iter().map(String::len).max().unwrap() <= 5, "{n}");
        }
        assert!(spread(0).is_empty());
    }

    #[test]
    fn file_name_order_equals_key_order() {
        // `_` sorts below every letter, so `<key>_x` sorts like `<key>`.
        let mut keys = spread(40);
        keys.push(between(Some(&keys[3].clone()), Some(&keys[4].clone())).unwrap());
        keys.push(between(Some(&keys[3].clone()), keys.last().map(String::as_str)).unwrap());
        let mut by_key = keys.clone();
        by_key.sort();
        let mut by_name: Vec<String> = keys
            .iter()
            .map(|k| format!("{k}_c001_narrator_x"))
            .collect();
        by_name.sort();
        let names_from_keys: Vec<String> = by_key
            .iter()
            .map(|k| format!("{k}_c001_narrator_x"))
            .collect();
        assert_eq!(by_name, names_from_keys);
    }
}
