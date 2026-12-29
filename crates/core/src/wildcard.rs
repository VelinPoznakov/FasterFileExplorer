use crate::text::fold_search;

/// Case-insensitive wildcard match of a whole name; linear-ish time (no exponential backtracking).
/// As everywhere in Windows, `*.*` also matches names without a dot.
pub fn wildcard_match(pattern: &str, name: &str) -> bool {
    if pattern == "*.*" {
        return true;
    }
    if pattern.is_ascii() && name.is_ascii() {
        let lower = |b: u8| b.to_ascii_lowercase();
        matches(pattern.bytes().map(lower), name.bytes().map(lower))
    } else {
        matches(
            pattern.chars().map(fold_search),
            name.chars().map(fold_search),
        )
    }
}

/// Only the most recent `*` ever needs to be reconsidered, so the cost is bounded by pattern length times name length.
fn matches<T, P, N>(mut pattern: P, mut name: N) -> bool
where
    T: PartialEq + From<u8>,
    P: Iterator<Item = T> + Clone,
    N: Iterator<Item = T> + Clone,
{
    let (star, any) = (T::from(b'*'), T::from(b'?'));
    // Pattern after the last `*`, and the part of the name that star has not swallowed yet.
    let mut retry: Option<(P, N)> = None;
    loop {
        let mut ahead = name.clone();
        let have = ahead.next();
        match pattern.next() {
            Some(p) if p == star => {
                retry = Some((pattern.clone(), name.clone()));
                continue;
            }
            None if have.is_none() => return true,
            Some(p) if have.as_ref().is_some_and(|h| p == any || p == *h) => {
                name = ahead;
                continue;
            }
            _ => {}
        }
        let Some((after_star, swallowed)) = &mut retry else {
            return false;
        };
        if swallowed.next().is_none() {
            return false;
        }
        pattern = after_star.clone();
        name = swallowed.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    #[test]
    fn patterns() {
        for (pattern, name, expected) in [
            ("*.txt", "a.TXT", true),
            ("*.txt", ".txt", true),
            ("*.txt", "a.txt.bak", false),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            ("a*b*c", "a--b--b-c", true),
            ("a*b*c", "a--b--b-", false),
            ("*", "", true),
            ("**", "x", true),
            ("?", "", false),
            ("", "", true),
            ("", "a", false),
            ("abc", "abc", true),
            ("abc", "abcd", false),
            ("*.*", "README", true),
            ("*.*", "a.b", true),
            ("a.*", "a.b", true),
            ("?.txt", "ж.txt", true),
            ("??.txt", "ж.txt", false),
            ("*ЖЕ*", "може би", true),
            ("ОТЧЕТ*", "отчет 1.doc", true),
            ("ж*", "abc", false),
            ("?", "😀", true),
        ] {
            assert_eq!(
                wildcard_match(pattern, name),
                expected,
                "{pattern} / {name}"
            );
        }
    }

    #[test]
    fn hostile_patterns_are_fast() {
        let name = "a".repeat(20_000);
        let start = std::time::Instant::now();
        assert!(!wildcard_match(&("*a".repeat(40) + "b"), &name));
        assert!(!wildcard_match(&format!("*{}b", "a?".repeat(20)), &name));
        assert!(start.elapsed().as_secs() < 3);
    }

    fn reference(pattern: &[char], name: &[char]) -> bool {
        match pattern.split_first() {
            None => name.is_empty(),
            Some(('*', rest)) => (0..=name.len()).any(|i| reference(rest, &name[i..])),
            Some(('?', rest)) => !name.is_empty() && reference(rest, &name[1..]),
            Some((c, rest)) => name.first() == Some(c) && reference(rest, &name[1..]),
        }
    }

    #[test]
    fn agrees_with_the_naive_definition() {
        let mut rng = Rng::new(5);
        for _ in 0..40_000 {
            let pattern = rng.string(&['a', 'b', '*', '*', '?', 'ж'], 7);
            let name = rng.string(&['a', 'b', 'a', 'ж'], 8);
            let chars = |s: &str| s.chars().collect::<Vec<_>>();
            assert_eq!(
                wildcard_match(&pattern, &name),
                reference(&chars(&pattern), &chars(&name)),
                "{pattern} / {name}"
            );
        }
    }
}
