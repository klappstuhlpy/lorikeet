use crate::{WireError, MAX_BODY};
use plist::Value;

pub fn plist_to_bytes(v: &Value) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).map_err(|e| WireError::Plist(e.to_string()))?;
    Ok(out)
}

const MAX_DEPTH: usize = 32;

fn too_deep(v: &Value) -> bool {
    let mut st = vec![(v, 1usize)];
    while let Some((v, d)) = st.pop() {
        let kids: Vec<&Value> = match v {
            Value::Array(a) => a.iter().collect(),
            Value::Dictionary(m) => m.values().collect(),
            _ => continue,
        };
        if d > MAX_DEPTH {
            return true;
        }
        st.extend(kids.into_iter().map(|k| (k, d + 1)));
    }
    false
}

/// Drop without recursion (the derived Drop of a 100k-deep Value would overflow the stack).
fn drop_flat(v: Value) {
    let mut st = vec![v];
    while let Some(v) = st.pop() {
        match v {
            Value::Array(a) => st.extend(a),
            Value::Dictionary(m) => st.extend(m.into_iter().map(|(_, v)| v)),
            _ => {}
        }
    }
}

/// Binary plists only (AirPlay never sends XML). The plist crate's binary reader and value
/// builder are iterative (and reject reference cycles), so parsing is stack-safe; nesting
/// deeper than 32 is rejected afterwards with an iterative walk and iterative drop.
/// ponytail: deep input is still fully parsed (bounded by the 16 MiB cap) before rejection.
pub fn plist_from_bytes(b: &[u8]) -> Result<Value, WireError> {
    if b.len() > MAX_BODY {
        return Err(WireError::BodyTooLarge);
    }
    if !b.starts_with(b"bplist00") {
        return Err(WireError::Plist("not a binary plist".into()));
    }
    // Trailer object count (len-24..len-16) larger than the input is impossible; avoids pre-allocation.
    if b.len() >= 40 {
        let n = u64::from_be_bytes(b[b.len() - 24..b.len() - 16].try_into().unwrap());
        if n > b.len() as u64 {
            return Err(WireError::Plist("object count exceeds input".into()));
        }
    }
    let v = Value::from_reader(std::io::Cursor::new(b)).map_err(|e| WireError::Plist(e.to_string()))?;
    if too_deep(&v) {
        drop_flat(v);
        return Err(WireError::Plist("nesting too deep".into()));
    }
    Ok(v)
}
