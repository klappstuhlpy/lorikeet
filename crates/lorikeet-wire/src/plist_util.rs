use crate::{WireError, MAX_BODY};

pub fn plist_to_bytes(v: &plist::Value) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).map_err(|e| WireError::Plist(e.to_string()))?;
    Ok(out)
}

pub fn plist_from_bytes(b: &[u8]) -> Result<plist::Value, WireError> {
    if b.len() > MAX_BODY {
        return Err(WireError::BodyTooLarge);
    }
    plist::Value::from_reader(std::io::Cursor::new(b)).map_err(|e| WireError::Plist(e.to_string()))
}
