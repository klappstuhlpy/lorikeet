use crate::WireError;

pub fn tlv8_encode(items: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (t, v) in items {
        if v.is_empty() {
            out.extend([*t, 0]);
        }
        for chunk in v.chunks(255) {
            out.push(*t);
            out.push(chunk.len() as u8);
            out.extend(chunk);
        }
    }
    out
}

/// Consecutive items of the same type whose previous fragment was exactly 255 bytes are joined (HAP rule).
pub fn tlv8_decode(buf: &[u8]) -> Result<Vec<(u8, Vec<u8>)>, WireError> {
    let mut out: Vec<(u8, Vec<u8>)> = Vec::new();
    let (mut i, mut last_full) = (0, false);
    while i < buf.len() {
        let (t, l) = (
            buf[i],
            *buf.get(i + 1).ok_or(WireError::TruncatedTlv)? as usize,
        );
        let v = buf.get(i + 2..i + 2 + l).ok_or(WireError::TruncatedTlv)?;
        match out.last_mut() {
            Some((lt, lv)) if last_full && *lt == t => lv.extend(v),
            _ => out.push((t, v.to_vec())),
        }
        last_full = l == 255;
        i += 2 + l;
    }
    Ok(out)
}
