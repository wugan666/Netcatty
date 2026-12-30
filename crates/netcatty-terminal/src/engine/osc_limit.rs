//! The terminal parser keeps an OSC sequence in memory until it ends. A server that never
//! ends one could use up all memory, so everything after a generous length is dropped.
use memchr::{memchr, memchr3};
use std::borrow::Cow;

/// Larger than the longest OSC 52 clipboard text that is accepted. Inline images
/// have their own limit and do not come through here.
const MAX_OSC: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    Text,
    Escape,
    Osc(usize),
}

#[derive(Default)]
pub(super) struct OscLimit {
    state: State,
}

impl OscLimit {
    pub(super) fn filter<'a>(&mut self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
        self.filter_to(bytes, MAX_OSC)
    }

    /// Follows the state changes of `vte`, which must agree on where an OSC starts and ends.
    fn filter_to<'a>(&mut self, bytes: &'a [u8], limit: usize) -> Cow<'a, [u8]> {
        let mut kept: Option<Vec<u8>> = None;
        let mut at = 0;
        while at < bytes.len() {
            let start = at;
            let mut keep = usize::MAX;
            match self.state {
                State::Text => match memchr(0x1b, &bytes[at..]) {
                    Some(offset) => {
                        at += offset + 1;
                        self.state = State::Escape;
                    }
                    None => at = bytes.len(),
                },
                State::Escape => {
                    self.state = match bytes[at] {
                        b']' => State::Osc(0),
                        0x18 | 0x1a => State::Text,
                        // Controls run without ending the escape sequence.
                        0x00..=0x1f | 0x7f..=0xff => State::Escape,
                        _ => State::Text,
                    };
                    at += 1;
                }
                State::Osc(used) => {
                    let rest = &bytes[at..];
                    let end = memchr3(0x07, 0x1b, 0x18, rest).unwrap_or(rest.len());
                    let end = memchr(0x1a, &rest[..end]).unwrap_or(end);
                    keep = limit.saturating_sub(used).min(end);
                    at += end;
                    self.state = State::Osc(used.saturating_add(end));
                    if end < rest.len() {
                        // The terminator itself always reaches the parser.
                        if keep < end {
                            let out = kept.get_or_insert_with(|| bytes[..start].to_vec());
                            out.extend_from_slice(&bytes[start..start + keep]);
                            out.push(rest[end]);
                        } else if let Some(out) = &mut kept {
                            out.extend_from_slice(&bytes[start..=at]);
                        }
                        self.state = if rest[end] == 0x1b { State::Escape } else { State::Text };
                        at += 1;
                        continue;
                    }
                }
            }
            if keep < at - start {
                let out = kept.get_or_insert_with(|| bytes[..start].to_vec());
                out.extend_from_slice(&bytes[start..start + keep]);
            } else if let Some(out) = &mut kept {
                out.extend_from_slice(&bytes[start..at]);
            }
        }
        kept.map_or(Cow::Borrowed(bytes), Cow::Owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(input: &[u8], chunk: usize, limit: usize) -> Vec<u8> {
        let mut filter = OscLimit::default();
        input.chunks(chunk).flat_map(|part| filter.filter_to(part, limit).into_owned()).collect()
    }

    #[test]
    fn only_the_excess_of_a_long_sequence_is_dropped() {
        for chunk in 1..12 {
            let text = "plain 中文 \x1b[31mred\x1b]0;ab\x07x\x1b]7;cd\x1b\\y\x1b\n]0;e\x18z".as_bytes();
            assert_eq!(run(text, chunk, 6), text);
            assert_eq!(run(b"a\x1b]0;123456789\x07b\x1b[1mc", chunk, 6), b"a\x1b]0;1234\x07b\x1b[1mc");
            assert_eq!(run(b"\x1b\x01\x1b]0;123456789\x1b\\ok", chunk, 6), b"\x1b\x01\x1b]0;1234\x1b\\ok");
            assert_eq!(run(b"\x1b]0;123456789", chunk, 6), b"\x1b]0;1234");
        }
    }

    #[test]
    fn unfinished_sequences_use_bounded_memory_and_the_terminal_recovers() {
        let mut filter = OscLimit::default();
        let mut passed = filter.filter(b"\x1b]0;").len();
        let block = vec![b'a'; 1024 * 1024];
        for _ in 0..40 {
            passed += filter.filter(&block).len();
        }
        assert!(passed <= MAX_OSC + 4);
        assert_eq!(&*filter.filter(b"\x07visible"), b"\x07visible");
    }
}
