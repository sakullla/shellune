//! ZMODEM's 16-bit frame check: CRC-16/XMODEM (polynomial 0x1021, initial value 0, no
//! reflection), sent high byte first. The 32-bit check is the standard CRC-32
//! (`crc32fast`), sent low byte first.

const TABLE: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// CRC-16/XMODEM of `data`.
pub fn crc16(data: &[u8]) -> u16 {
    crc16_update(0, data)
}

pub(crate) fn crc16_update(crc: u16, data: &[u8]) -> u16 {
    data.iter().fold(crc, |crc, &byte| {
        (crc << 8) ^ TABLE[usize::from((crc >> 8) as u8 ^ byte)]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_matches_the_xmodem_check_value() {
        assert_eq!(crc16(b"123456789"), 0x31c3);
        assert_eq!(crc16(b""), 0);
        assert_eq!(crc16_update(crc16(b"1234"), b"56789"), 0x31c3);
    }
}
