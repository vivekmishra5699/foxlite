//! Strong passwords for new accounts: three groups of six letters and
//! digits (`fuxmu2-Vabqid-pynhir`), which nearly every site's rules accept
//! and which can still be read aloud or typed on a TV. The letters leave out
//! look-alikes (l, I, O, 0, 1). About 100 bits of randomness, from the
//! system.

const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
const DIGIT: &[u8] = b"23456789";

const GROUPS: usize = 3;
const GROUP: usize = 6;

/// Fill `buf` from the system's random generator.
pub fn random(buf: &mut [u8]) -> Result<(), String> {
    getrandom::fill(buf).map_err(|e| format!("no system randomness: {e}"))
}

/// A number below `n`, every one equally likely.
fn below(n: usize) -> Result<usize, String> {
    debug_assert!((1..=256).contains(&n));
    let limit = 256 - 256 % n;
    loop {
        let mut b = [0u8; 1];
        random(&mut b)?;
        if usize::from(b[0]) < limit {
            return Ok(usize::from(b[0]) % n);
        }
    }
}

fn pick(set: &[u8]) -> Result<char, String> {
    Ok(char::from(set[below(set.len())?]))
}

/// A new password; `max` is the field's `maxlength`, when it has one.
/// `None` when the field is too short for a password worth suggesting.
pub fn password(max: Option<usize>) -> Result<Option<String>, String> {
    let full = GROUPS * GROUP + GROUPS - 1;
    let max = max.unwrap_or(full);
    if max < 12 {
        return Ok(None);
    }
    let letters = if max >= full { GROUPS * GROUP } else { max };
    let all: Vec<u8> = [LOWER, UPPER, DIGIT].concat();
    let mut chars = (0..letters)
        .map(|_| pick(&all))
        .collect::<Result<Vec<char>, String>>()?;
    // Sites ask for "one of each": put one of each at three random places.
    let mut places: Vec<usize> = (0..letters).collect();
    for set in [LOWER, UPPER, DIGIT] {
        let at = places.swap_remove(below(places.len())?);
        chars[at] = pick(set)?;
    }
    if max < full {
        return Ok(Some(chars.into_iter().collect()));
    }
    let groups: Vec<String> = chars.chunks(GROUP).map(|g| g.iter().collect()).collect();
    Ok(Some(groups.join("-")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggested_passwords_please_password_rules() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            let p = password(None).unwrap().unwrap();
            assert_eq!(p.len(), 20);
            assert_eq!(p.split('-').map(str::len).collect::<Vec<_>>(), [6, 6, 6]);
            assert!(p.bytes().any(|b| b.is_ascii_lowercase()));
            assert!(p.bytes().any(|b| b.is_ascii_uppercase()));
            assert!(p.bytes().any(|b| b.is_ascii_digit()));
            assert!(!p.contains(['l', 'I', 'O', '0', '1']), "{p}");
            assert!(seen.insert(p));
        }
    }

    #[test]
    fn short_fields_get_a_shorter_one_or_none() {
        assert_eq!(password(Some(16)).unwrap().unwrap().len(), 16);
        assert_eq!(password(Some(12)).unwrap().unwrap().len(), 12);
        assert_eq!(password(Some(8)).unwrap(), None);
        assert_eq!(password(Some(500)).unwrap().unwrap().len(), 20);
    }

    #[test]
    fn picks_are_even() {
        let mut counts = [0u32; 10];
        for _ in 0..20_000 {
            counts[below(10).unwrap()] += 1;
        }
        assert!(
            counts.iter().all(|c| (1_700..2_300).contains(c)),
            "{counts:?}"
        );
    }
}
