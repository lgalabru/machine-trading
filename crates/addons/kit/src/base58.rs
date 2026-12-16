//! Base58 in Bitcoin's alphabet: how Solana's JSON writes addresses,
//! signatures, instruction data and whole transactions.

/// The most bytes [`encode`] takes and [`decode`] returns: a v1
/// transaction's size (SIMD-0385), the largest thing Solana writes in
/// base58. Base58 is quadratic in its length, so it is bounded.
pub const DECODED_BYTES_MAX: usize = 4096;

/// The longest text [`decode`] reads: the digits of the largest
/// [`DECODED_BYTES_MAX`]-byte value, ⌊32768 / log₂ 58⌋ + 1 = 5594.
pub const TEXT_BYTES_MAX: usize = 5594;

/// Why a text isn't base58 of the expected size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Base58Error {
    #[error("base58 text past {TEXT_BYTES_MAX} digits or {DECODED_BYTES_MAX} bytes")]
    TooLong,
    #[error("byte {index} of the text is not a base58 digit")]
    InvalidDigit { index: usize },
    #[error("base58 text decodes to {decoded} bytes, not {expected}")]
    WrongLength { decoded: usize, expected: usize },
}

/// `bytes` as base58 text. `bytes` holds at most [`DECODED_BYTES_MAX`]:
/// longer is a caller's bug.
pub fn encode(bytes: &[u8]) -> String {
    assert!(
        bytes.len() <= DECODED_BYTES_MAX,
        "base58 input of {} bytes",
        bytes.len()
    );
    bs58::encode(bytes).into_string()
}

/// The bytes base58 `text` writes, refused past [`TEXT_BYTES_MAX`] digits
/// or [`DECODED_BYTES_MAX`] bytes (a text at the digit limit can still
/// write one byte more).
pub fn decode(text: &str) -> Result<Vec<u8>, Base58Error> {
    if text.len() > TEXT_BYTES_MAX {
        return Err(Base58Error::TooLong);
    }
    let bytes = bs58::decode(text).into_vec().map_err(|error| match error {
        bs58::decode::Error::InvalidCharacter { index, .. }
        | bs58::decode::Error::NonAsciiCharacter { index } => Base58Error::InvalidDigit { index },
        _ => unreachable!("into_vec grows its buffer, so only a bad digit fails: {error}"),
    })?;
    if bytes.len() > DECODED_BYTES_MAX {
        return Err(Base58Error::TooLong);
    }
    Ok(bytes)
}

/// The `N` bytes base58 `text` writes: an address (32) or a signature (64).
pub fn decode_array<const N: usize>(text: &str) -> Result<[u8; N], Base58Error> {
    let bytes = decode(text)?;
    let decoded = bytes.len();
    bytes.try_into().map_err(|_| Base58Error::WrongLength {
        decoded,
        expected: N,
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn known_texts_encode_and_decode_both_ways() {
        let table: [(&[u8], &str); 6] = [
            (&[], ""),
            (&[0], "1"),
            (&[0, 0, 0, 1], "1112"),
            (&[57], "z"),
            (&[58], "21"),
            (b"Hello World!", "2NEpo7TZRRrLZSi2U"),
        ];
        for (bytes, text) in table {
            assert_eq!(encode(bytes), text);
            assert_eq!(decode(text).unwrap(), bytes);
        }
    }

    #[test]
    fn addresses_decode_to_their_32_bytes() {
        assert_eq!(
            decode_array::<32>("11111111111111111111111111111111"),
            Ok([0; 32])
        );
        assert_eq!(
            encode(&[0xff; 32]),
            "JEKNVnkbo3jma5nREBBJCDoXFVeKkD56V3xKrvRmWxFG"
        );
        let token: [u8; 32] = decode_array("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA").unwrap();
        assert_eq!(
            encode(&token),
            "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"
        );
        assert_eq!(encode(&[7; 64]).len(), 87);
    }

    #[test]
    fn a_wrong_size_is_refused() {
        assert_eq!(
            decode_array::<32>("1111111111111111111111111111111"),
            Err(Base58Error::WrongLength {
                decoded: 31,
                expected: 32
            })
        );
        assert_eq!(
            decode_array::<64>(&encode(&[1; 32])),
            Err(Base58Error::WrongLength {
                decoded: 32,
                expected: 64
            })
        );
    }

    #[test]
    fn a_digit_outside_the_alphabet_is_refused_at_its_byte() {
        for (text, index) in [
            ("0", 0),
            ("2O", 1),
            ("21I", 2),
            ("l", 0),
            ("2+", 1),
            ("1é", 1),
        ] {
            assert_eq!(
                decode(text),
                Err(Base58Error::InvalidDigit { index }),
                "{text}"
            );
        }
    }

    #[test]
    fn the_largest_value_is_read_and_anything_larger_refused() {
        let largest = encode(&[0xff; DECODED_BYTES_MAX]);
        assert_eq!(largest.len(), TEXT_BYTES_MAX);
        assert_eq!(decode(&largest).unwrap(), [0xff; DECODED_BYTES_MAX]);
        // As many digits, but a larger value: one byte too many.
        assert_eq!(
            decode(&"z".repeat(TEXT_BYTES_MAX)),
            Err(Base58Error::TooLong)
        );
        assert_eq!(
            decode(&"1".repeat(TEXT_BYTES_MAX)),
            Err(Base58Error::TooLong)
        );
        assert_eq!(
            decode(&"2".repeat(TEXT_BYTES_MAX + 1)),
            Err(Base58Error::TooLong)
        );
        assert_eq!(
            decode(&"1".repeat(DECODED_BYTES_MAX)).unwrap(),
            [0; DECODED_BYTES_MAX]
        );
    }

    #[test]
    #[should_panic(expected = "base58 input of 4097 bytes")]
    fn encoding_past_the_limit_is_a_bug() {
        encode(&[0; DECODED_BYTES_MAX + 1]);
    }

    proptest! {
        #[test]
        fn bytes_round_trip(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
            let text = encode(&bytes);
            let zeros = bytes.iter().take_while(|&&byte| byte == 0).count();
            prop_assert!(text.bytes().take(zeros).all(|digit| digit == b'1'));
            prop_assert_eq!(decode(&text).unwrap(), bytes);
        }
    }
}
