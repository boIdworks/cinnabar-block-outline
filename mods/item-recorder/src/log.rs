//! The lines written to standard output, which Cinnabar copies into `client.log`.

use std::collections::VecDeque;

/// Marks this mod's lines in `client.log`.
pub const TAG: &str = "[item-rec]";
/// Marks the continuation of a line split to fit the host's 1024-byte log lines.
pub const MORE: &str = "[item-rec]+";
/// Text per log line, below the host's 1024-byte limit with room for the tag.
const CHUNK: usize = 900;
/// Log bytes written per callback; the host allows 16 KiB and drops the rest.
const BYTES_PER_CALL: usize = 12 * 1024;

/// Which way a batch travels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Way {
    FromServer,
    FromClient,
}

#[derive(Default)]
pub struct Log {
    pending: VecDeque<String>,
}

impl Log {
    pub fn note(&mut self, text: impl Into<String>) {
        let text: String = text.into().replace(['\r', '\n'], "\\n");
        let mut rest = text.as_str();
        let mut tag = TAG;
        loop {
            let mut cut = rest.len().min(CHUNK);
            while !rest.is_char_boundary(cut) {
                cut -= 1;
            }
            let (head, tail) = rest.split_at(cut);
            self.pending.push_back(format!("{tag} {head}"));
            tag = MORE;
            rest = tail;
            if rest.is_empty() {
                break;
            }
        }
    }

    /// Takes the lines to write in this callback, keeping the rest for later ones.
    pub fn drain(&mut self) -> Vec<String> {
        let mut budget = BYTES_PER_CALL;
        let mut lines = Vec::new();
        while let Some(line) = self.pending.front() {
            if line.len() + 1 > budget {
                break;
            }
            budget -= line.len() + 1;
            lines.extend(self.pending.pop_front());
        }
        lines
    }
}

pub fn hex(bytes: &[u8], limit: usize) -> String {
    let mut out: String = bytes
        .iter()
        .take(limit)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if bytes.len() > limit {
        out.push_str(&format!("..(+{} bytes)", bytes.len() - limit));
    }
    out
}

/// Appends a chat line that only this player sees.
pub fn system_message(batch: &mut Vec<u8>, message: &str) {
    use crate::wire::{push_packet, write_string, write_var_u32};
    const TEXT: u32 = 9;
    let mut body = vec![0]; // not localized
    write_var_u32(&mut body, 0); // message only
    body.push(0); // raw text
    write_string(&mut body, message);
    write_string(&mut body, ""); // sender XUID
    write_string(&mut body, ""); // platform ID
    body.push(0); // no filtered message
    push_packet(batch, TEXT, &body);
}
