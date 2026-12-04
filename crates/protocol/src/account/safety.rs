//! The identity verification code between two accounts (key hierarchy,
//! section 3; wire format, section 5.4).

use crate::wire::label::hash as hash_label;
use crate::wire::ops::hash;
use crate::wire::{Encode, Id, SignaturePublicKey, Writer};

struct SafetyNumberInput<'a> {
    account: Id,
    identity_key: &'a SignaturePublicKey,
}

impl Encode for SafetyNumberInput<'_> {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.identity_key.encode(writer);
    }
}

/// The sixty-digit code that two users compare, in an order that does not
/// depend on which account computes it.
pub fn safety_number(
    first: (Id, &SignaturePublicKey),
    second: (Id, &SignaturePublicKey),
) -> String {
    let digits = |(account, identity_key): (Id, &SignaturePublicKey)| {
        let value = hash(
            hash_label::SAFETY_NUMBER,
            &SafetyNumberInput {
                account,
                identity_key,
            },
        );
        let text: String = value.0[..30]
            .chunks(5)
            .map(|chunk| {
                let number = chunk
                    .iter()
                    .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
                format!("{:05}", number % 100_000)
            })
            .collect();
        (value, text)
    };
    let (first_hash, first_digits) = digits(first);
    let (second_hash, second_digits) = digits(second);
    if first_hash <= second_hash {
        first_digits + &second_digits
    } else {
        second_digits + &first_digits
    }
}

/// The sixty-digit code in twelve groups of five digits.
pub fn grouped_safety_number(number: &str) -> String {
    number
        .as_bytes()
        .chunks(5)
        .map(|chunk| core::str::from_utf8(chunk).expect("digits"))
        .collect::<Vec<_>>()
        .join(" ")
}
