use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use std::io::{Read, Write};
pub fn pack(raw: &[u8]) -> std::io::Result<Vec<u8>> {
    gzip(raw, Compression::fast())
}
pub fn pack_states(raw: &[u8]) -> std::io::Result<Vec<u8>> {
    gzip(raw, Compression::new(3))
}
fn gzip(raw: &[u8], level: Compression) -> std::io::Result<Vec<u8>> {
    let mut writer = GzEncoder::new(Vec::new(), level);
    writer.write_all(raw)?;
    writer.finish()
}
pub fn unpack(raw: &[u8], limit: usize) -> std::io::Result<Vec<u8>> {
    let mut result = Vec::new();
    MultiGzDecoder::new(raw)
        .take(limit as u64 + 1)
        .read_to_end(&mut result)?;
    if result.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "decompressed data too large",
        ));
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_gzip() {
        let packed = pack(&vec![b'x'; 1024]).unwrap();
        assert!(unpack(&packed, 1023).is_err());
        assert_eq!(unpack(&packed, 1024).unwrap(), vec![b'x'; 1024]);
        let mut truncated = packed.clone();
        truncated.pop();
        assert!(unpack(&truncated, 1024).is_err());
        let mut combined = packed.clone();
        combined.extend(packed);
        assert!(unpack(&combined, 1024).is_err());
        assert_eq!(unpack(&combined, 2048).unwrap().len(), 2048);
    }
}
