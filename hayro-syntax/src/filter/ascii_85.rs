use crate::trivia::is_white_space_character;
use crate::{Limit, filter::DecodeMode};
use alloc::vec::Vec;

pub(crate) fn decode(data: &[u8], limit: Limit<usize>, mode: DecodeMode) -> Option<Vec<u8>> {
    const POW_85: [u32; 5] = [52200625, 614125, 7225, 85, 1];

    let mut reader = data.iter().copied();

    let flush_group = |group: &mut Vec<u8>, decoded: &mut Vec<u8>| -> Option<()> {
        let (digits, output_len): ([u32; 5], usize) = match group.len() {
            0 => return Some(()),
            1 => return None,
            2 => (
                [group[0], group[1], b'u', b'u', b'u'].map(|b| (b - b'!') as u32),
                1,
            ),
            3 => (
                [group[0], group[1], group[2], b'u', b'u'].map(|b| (b - b'!') as u32),
                2,
            ),
            4 => (
                [group[0], group[1], group[2], group[3], b'u'].map(|b| (b - b'!') as u32),
                3,
            ),
            5 => (
                [group[0], group[1], group[2], group[3], group[4]].map(|b| (b - b'!') as u32),
                4,
            ),
            _ => unreachable!(),
        };

        let value = digits[0]
            .checked_mul(POW_85[0])?
            .checked_add(digits[1].checked_mul(POW_85[1])?)?
            .checked_add(digits[2].checked_mul(POW_85[2])?)?
            .checked_add(digits[3].checked_mul(POW_85[3])?)?
            .checked_add(digits[4])?;

        if !limit.permits(decoded.len().checked_add(output_len)?) {
            return None;
        }
        decoded.extend_from_slice(&value.to_be_bytes()[..output_len]);
        group.clear();
        Some(())
    };

    let capacity = data.len().saturating_mul(4) / 5;
    let mut decoded = Vec::with_capacity(capacity.min(limit.bound().unwrap_or(usize::MAX)));
    let mut group = Vec::with_capacity(5);

    loop {
        let Some(b) = reader.find(|&b| !is_white_space_character(b)) else {
            if mode == DecodeMode::Complete {
                return None;
            }
            // Be lenient and accept what we have (see PDFBOX-5910).
            flush_group(&mut group, &mut decoded)?;

            return Some(decoded);
        };

        match b {
            b'!'..=b'u' => {
                group.push(b);

                if group.len() == 5 {
                    flush_group(&mut group, &mut decoded)?;
                }
            }
            b'z' => {
                if mode == DecodeMode::Complete && !group.is_empty() {
                    return None;
                }
                flush_group(&mut group, &mut decoded)?;
                if !limit.permits(decoded.len().checked_add(4)?) {
                    return None;
                }
                decoded.extend_from_slice(&[0, 0, 0, 0]);
            }
            b'~' => {
                if mode == DecodeMode::Complete
                    && (reader.find(|&byte| !is_white_space_character(byte)) != Some(b'>')
                        || !reader.all(is_white_space_character))
                {
                    return None;
                }
                // Recovery mode accepts a missing terminator.
                flush_group(&mut group, &mut decoded)?;

                return Some(decoded);
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Limit, filter::DecodeMode};
    fn decode(data: &[u8], limit: Limit<usize>) -> Option<Vec<u8>> {
        super::decode(data, limit, DecodeMode::Recover)
    }

    #[test]
    fn ascii85_zero_group_expansion_limit() {
        assert!(decode(b"zz~>", Limit::AtMost(7)).is_none());
        assert_eq!(decode(b"zz~>", Limit::AtMost(8)).unwrap(), [0; 8]);
    }
}
