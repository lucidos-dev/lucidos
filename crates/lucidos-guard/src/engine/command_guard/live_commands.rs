//! The commands a shell line or Python code really runs: past quotes, heredocs,
//! brace lists and substitutions.

mod braces;
mod live_segments;
mod operations;
mod words;

pub(super) use braces::expanded_word as brace_expanded_word;
pub(super) use live_segments::{live_segments, Input};
pub(super) use operations::{disk as formats_or_overwrites_disk, names_command};
pub(super) use words::{with_unread_as_words, OUTPUT as HELD_OUTPUT};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn braces_around_a_disk_command_are_stopped() {
        for command in [
            "{mkfs.ext4,/dev/sda}",
            "{dd,if=/dev/zero,of=/dev/sda}",
            "sudo {mkfs.ext4,/dev/sda}",
        ] {
            assert!(formats_or_overwrites_disk(command, false), "{command}");
        }
        for command in ["echo {mkfs.ext4,/dev/sda}", "{ls,/dev/sda}"] {
            assert!(!formats_or_overwrites_disk(command, false), "{command}");
        }
    }
}
