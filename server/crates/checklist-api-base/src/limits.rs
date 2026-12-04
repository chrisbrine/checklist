pub const KIB: usize = 1024;
pub const MIB: usize = 1024 * KIB;

pub const MAX_REQUEST_TARGET: usize = 16 * KIB;
pub const ORDINARY_FRAME_BYTES: usize = MIB;
pub const DOCUMENT_FRAME_BYTES: usize = 8 * MIB;
pub const ORDINARY_REQUESTS: usize = 64;
pub const DOCUMENT_REQUESTS: usize = 4;
pub const TRANSIENT_BYTES: usize = 48 * MIB;
pub const ORDINARY_OUTPUT_BYTES: usize = 256 * KIB;
pub const JSON_DEPTH: usize = 64;
pub const PART_BYTES: usize = 256 * KIB;
#[cfg(feature = "difftest-fixture")]
pub const STORED_ENVELOPE_BYTES: usize = 16 * MIB;
#[cfg(feature = "difftest-fixture")]
pub const STORED_ENVELOPE_PARTS: usize = 64;

/// Allowance for a JSON node or object key and its container, capacity slack,
/// and parser bookkeeping. String storage is charged separately.
const JSON_NODE_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LimitError {
    Depth,
    DecodedBytes,
}

/// Estimate the storage needed to decode a JSON frame before building a tree.
///
/// The parser still validates grammar and UTF-8. Counting tokens here bounds
/// allocations even for frames dominated by tiny values or oversized arrays.
pub fn decoded_json_charge(frame: &[u8], max_charge: usize) -> Result<usize, LimitError> {
    // UTF-8 output of JSON escapes never exceeds the source byte length.
    // Allow for retained strings, parser scratch and their capacity growth.
    let mut charge = frame.len().saturating_mul(4);
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut in_atom = false;

    for &byte in frame {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        let node = match byte {
            b'"' => {
                in_string = true;
                in_atom = false;
                true
            }
            b'[' | b'{' => {
                depth += 1;
                if depth > JSON_DEPTH {
                    return Err(LimitError::Depth);
                }
                in_atom = false;
                true
            }
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
                in_atom = false;
                false
            }
            b' ' | b'\t' | b'\n' | b'\r' | b',' | b':' => {
                in_atom = false;
                false
            }
            _ => {
                let first = !in_atom;
                in_atom = true;
                first
            }
        };
        if node {
            charge = charge.saturating_add(JSON_NODE_BYTES);
        }
        if charge > max_charge {
            return Err(LimitError::DecodedBytes);
        }
    }
    Ok(charge)
}
