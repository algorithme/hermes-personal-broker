//! The opaque message id handed out by `search` and accepted by `read`.
//!
//! Wire form: `{uid_validity}.{uid}.{hex(mailbox)}`, where the mailbox is the raw name the
//! server listed (modified UTF-7 included), so it goes back into EXAMINE unchanged.

use std::fmt::Write;

use crate::tools::BrokerError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageId {
    pub mailbox: String,
    pub uid_validity: u32,
    pub uid: u32,
}

impl MessageId {
    pub fn encode(&self) -> String {
        let mut out = format!("{}.{}.", self.uid_validity, self.uid);
        for byte in self.mailbox.bytes() {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    pub fn decode(id: &str) -> Result<Self, BrokerError> {
        let mut fields = id.splitn(3, '.');
        let (Some(uid_validity), Some(uid), Some(mailbox)) =
            (fields.next(), fields.next(), fields.next())
        else {
            return Err(BrokerError::BadId);
        };
        let number = |s: &str| -> Option<u32> {
            s.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| s.parse().ok())
                .flatten()
                .filter(|&n| n != 0)
        };
        let (Some(uid_validity), Some(uid)) = (number(uid_validity), number(uid)) else {
            return Err(BrokerError::BadId);
        };
        if mailbox.is_empty() || mailbox.len() % 2 != 0 {
            return Err(BrokerError::BadId);
        }
        let bytes = (0..mailbox.len())
            .step_by(2)
            .map(|i| {
                mailbox
                    .get(i..i + 2)
                    .and_then(|pair| u8::from_str_radix(pair, 16).ok())
            })
            .collect::<Option<Vec<u8>>>()
            .ok_or(BrokerError::BadId)?;
        let mailbox = String::from_utf8(bytes).map_err(|_| BrokerError::BadId)?;
        Ok(Self {
            mailbox,
            uid_validity,
            uid,
        })
    }

    /// Fails with `StaleId` if the mailbox's UIDVALIDITY changed since the id was issued.
    pub fn check_fresh(&self, current_uid_validity: u32) -> Result<(), BrokerError> {
        if self.uid_validity == current_uid_validity {
            Ok(())
        } else {
            Err(BrokerError::StaleId)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for mailbox in [
            "INBOX",
            "[Gmail]/All Mail",
            "[Gmail]/Tous les messages",
            "&AMk-l&AOk-ments envoy&AOk-s",
            "a.b.c",
        ] {
            let id = MessageId {
                mailbox: mailbox.into(),
                uid_validity: 4_000_000_000,
                uid: 7,
            };
            assert_eq!(MessageId::decode(&id.encode()), Ok(id));
        }
        assert_eq!(
            MessageId {
                mailbox: "INBOX".into(),
                uid_validity: 3,
                uid: 42
            }
            .encode(),
            "3.42.494e424f58"
        );
    }

    #[test]
    fn malformed_ids_are_rejected() {
        for bad in [
            "",
            "3.42",
            "3.42.",
            "x.42.494e424f58",
            "3.0.494e424f58",
            "0.42.494e424f58",
            "3.42.494e424f5",
            "3.42.zz",
            "3.99999999999.494e424f58",
            "-3.42.494e424f58",
            "3.42.ff",
            "3.42.c3a9é",
        ] {
            assert_eq!(MessageId::decode(bad), Err(BrokerError::BadId), "{bad:?}");
        }
    }

    #[test]
    fn stale_uid_validity_is_reported() {
        let id = MessageId {
            mailbox: "INBOX".into(),
            uid_validity: 3,
            uid: 42,
        };
        assert_eq!(id.check_fresh(3), Ok(()));
        assert_eq!(id.check_fresh(4), Err(BrokerError::StaleId));
    }
}
