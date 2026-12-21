use crate::{WireError, MAX_BODY};
use plist::Value;

pub fn plist_to_bytes(v: &Value) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out)
        .map_err(|e| WireError::Plist(e.to_string()))?;
    Ok(out)
}

const MAX_DEPTH: usize = 32;
const MAX_PLIST_NODES: u64 = 100_000;

fn be(b: &[u8]) -> Option<u64> {
    if b.len() > 8 {
        return None;
    }
    Some(b.iter().fold(0u64, |a, &x| (a << 8) | x as u64))
}

/// Validates the bplist structure without building a tree: bounds, cycles, and the EXPANDED node
/// count / depth reachable from the top object (shared refs are expanded by the plist crate).
fn validate_bplist(b: &[u8]) -> Result<(), WireError> {
    let bad = |m: &str| WireError::Plist(m.to_string());
    if b.len() < 8 + 1 + 32 {
        return Err(bad("too short"));
    }
    let t = &b[b.len() - 32..];
    let (osz, rsz) = (t[6] as usize, t[7] as usize);
    let (num, top, tab) = (
        be(&t[8..16]).unwrap(),
        be(&t[16..24]).unwrap(),
        be(&t[24..32]).unwrap(),
    );
    if !(1..=8).contains(&osz) || !(1..=8).contains(&rsz) {
        return Err(bad("bad int size"));
    }
    let end = (b.len() - 32) as u64; // object data and table must lie before the trailer
    if num == 0 || num > b.len() as u64 || top >= num {
        return Err(bad("bad object count/top"));
    }
    if tab < 8 || tab.saturating_add(num.saturating_mul(osz as u64)) > end {
        return Err(bad("bad offset table"));
    }
    let (num, tab) = (num as usize, tab as usize);
    let offset = |i: usize| -> Result<usize, WireError> {
        let o = be(&b[tab + i * osz..tab + (i + 1) * osz]).unwrap();
        if o < 8 || o >= end {
            return Err(bad("object offset out of range"));
        }
        Ok(o as usize)
    };
    // child refs of object i (dict keys included); empty for leaves
    let children = |i: usize| -> Result<Vec<usize>, WireError> {
        let o = offset(i)?;
        let m = b[o];
        let (kind, mut len, mut p) = (m >> 4, (m & 0xF) as u64, o + 1);
        if !matches!(kind, 0xA | 0xC | 0xD) {
            return Ok(vec![]);
        }
        if len == 0xF {
            let im = *b.get(p).ok_or_else(|| bad("truncated"))?;
            if im >> 4 != 1 || (im & 0xF) > 3 {
                return Err(bad("bad length marker"));
            }
            let n = 1usize << (im & 0xF);
            len = be(b.get(p + 1..p + 1 + n).ok_or_else(|| bad("truncated"))?).unwrap();
            p += 1 + n;
        }
        let cnt = len
            .checked_mul(if kind == 0xD { 2 } else { 1 })
            .ok_or_else(|| bad("overflow"))?;
        let bytes = cnt.checked_mul(rsz as u64).ok_or_else(|| bad("overflow"))?;
        if (p as u64).saturating_add(bytes) > end {
            return Err(bad("truncated container"));
        }
        (0..cnt as usize)
            .map(|k| {
                let r = be(&b[p + k * rsz..p + (k + 1) * rsz]).unwrap();
                if r >= num as u64 {
                    Err(bad("ref out of range"))
                } else {
                    Ok(r as usize)
                }
            })
            .collect()
    };
    // iterative DFS: (obj, children, next child); memo = (expanded count, height)
    let mut memo: Vec<Option<(u64, usize)>> = vec![None; num];
    let mut on_stack = vec![false; num];
    let top = top as usize;
    let mut st: Vec<(usize, Vec<usize>, usize, u64, usize)> = vec![(top, children(top)?, 0, 1, 1)];
    on_stack[top] = true;
    let mut ret: Option<(u64, usize)> = None;
    while let Some(fr) = st.last_mut() {
        if let Some((c, h)) = ret.take() {
            fr.3 = fr.3.saturating_add(c);
            fr.4 = fr.4.max(h + 1);
            if fr.3 > MAX_PLIST_NODES {
                return Err(bad("too many nodes"));
            }
            if fr.4 > MAX_DEPTH {
                return Err(bad("nesting too deep"));
            }
        }
        if fr.2 < fr.1.len() {
            let c = fr.1[fr.2];
            fr.2 += 1;
            if let Some(m) = memo[c] {
                ret = Some(m);
                continue;
            }
            if on_stack[c] {
                return Err(bad("reference cycle"));
            }
            on_stack[c] = true;
            let ch = children(c)?;
            st.push((c, ch, 0, 1, 1));
        } else {
            let (o, _, _, c, h) = st.pop().unwrap();
            on_stack[o] = false;
            memo[o] = Some((c, h));
            ret = Some((c, h));
        }
    }
    Ok(())
}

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
    validate_bplist(b)?;
    let v =
        Value::from_reader(std::io::Cursor::new(b)).map_err(|e| WireError::Plist(e.to_string()))?;
    if too_deep(&v) {
        drop_flat(v);
        return Err(WireError::Plist("nesting too deep".into()));
    }
    Ok(v)
}
