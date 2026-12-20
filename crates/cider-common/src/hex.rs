const DIGITS: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
];
const NIBBLE_BITS: u8 = 4;
const LOW_NIBBLE: u8 = 0x0f;

/// `bytes` as lowercase hex, two digits per byte.
pub fn lower(bytes: &[u8]) -> String {
    bytes
        .iter()
        .flat_map(|byte| [byte >> NIBBLE_BITS, byte & LOW_NIBBLE])
        .map(|nibble| DIGITS[usize::from(nibble)])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::lower;

    #[test]
    fn lower_writes_two_lowercase_digits_per_byte() {
        assert_eq!(lower(&[]), "");
        assert_eq!(lower(&[0x00, 0xff]), "00ff");
    }
}
