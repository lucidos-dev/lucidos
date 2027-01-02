//! Parses Linux `/proc/<pid>/stat` without allocating, so the signal
//! handler can use it too.

pub(crate) struct Stat<'a> {
    pub name: &'a [u8],
    pub parent_pid: i32,
}

/// The format is `pid (comm) state ppid ...`. The name may hold spaces and
/// parentheses, so it ends at the last `)`.
pub(crate) fn parse(raw: &[u8]) -> Option<Stat<'_>> {
    let open = raw.iter().position(|b| *b == b'(')?;
    let close = raw.iter().rposition(|b| *b == b')')?;
    if close <= open {
        return None;
    }
    let mut fields = raw[close + 1..]
        .split(|b| *b == b' ')
        .filter(|field| !field.is_empty());
    fields.next()?;
    let parent = fields.next()?;
    let mut parent_pid: i32 = 0;
    for digit in parent {
        if !digit.is_ascii_digit() {
            return None;
        }
        parent_pid = parent_pid
            .checked_mul(10)?
            .checked_add(i32::from(digit - b'0'))?;
    }
    Some(Stat {
        name: &raw[open + 1..close],
        parent_pid,
    })
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn a_name_with_spaces_and_parentheses_ends_at_the_last_parenthesis() {
        let stat = parse(b"4242 (my (odd) tool) S 17 4242 4242 0 -1").unwrap();
        assert_eq!(stat.name, b"my (odd) tool");
        assert_eq!(stat.parent_pid, 17);
    }

    #[test]
    fn a_truncated_line_is_unreadable() {
        assert!(parse(b"4242 (sh) S").is_none());
        assert!(parse(b"4242 sh S 1").is_none());
    }
}
