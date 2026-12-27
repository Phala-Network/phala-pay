//! ABI boundary of the forwarder factory: views, the public `flush` call, and its events.

use alloy_primitives::{Address, B256, Bytes, LogData, U256};
use alloy_sol_types::{SolCall, SolEvent, sol};

sol! {
    function balanceOf(address account) external view returns (uint256);
    function flush(address treasury, bytes32[] salts, address token) external;
    event ForwarderCreated(
        bytes32 indexed salt,
        address indexed forwarder,
        address indexed treasury
    );
    event Flushed(
        bytes32 indexed salt,
        address indexed forwarder,
        address indexed token,
        address treasury,
        uint256 amount
    );
    event FlushFailed(
        bytes32 indexed salt,
        address indexed forwarder,
        address indexed token,
        bytes reason
    );
}

/// A decoded `ForwarderFactory.ForwarderCreated` event: a forwarder clone was deployed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodedForwarderCreated {
    /// CREATE2 salt identifying the forwarder.
    pub salt: B256,
    /// Deployed forwarder address.
    pub forwarder: Address,
    /// Treasury the forwarder pays, its only immutable argument.
    pub treasury: Address,
}

/// A decoded `ForwarderFactory.Flushed` event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodedFlushed {
    /// CREATE2 salt identifying the forwarder.
    pub salt: B256,
    /// Forwarder address emptied by the factory.
    pub forwarder: Address,
    /// Token transferred to the treasury.
    pub token: Address,
    /// Treasury the forwarder paid, its only immutable argument.
    pub treasury: Address,
    /// Amount that left the forwarder.
    pub amount: U256,
}

/// A decoded `ForwarderFactory.FlushFailed` event: one target of a batch whose transfer failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedFlushFailed {
    /// CREATE2 salt identifying the forwarder.
    pub salt: B256,
    /// Forwarder address whose flush failed.
    pub forwarder: Address,
    /// Token that could not be transferred.
    pub token: Address,
    /// Revert data, truncated by the factory to 256 bytes.
    pub reason: Bytes,
}

/// One event of the factory, whoever called it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FactoryEvent {
    /// A forwarder was deployed.
    ForwarderCreated(DecodedForwarderCreated),
    /// A forwarder paid its treasury.
    Flushed(DecodedFlushed),
    /// A forwarder's transfer failed and the batch moved on.
    FlushFailed(DecodedFlushFailed),
}

impl FactoryEvent {
    /// Decodes one factory log by its signature topic.
    pub fn decode(log: &LogData) -> Result<Self, alloy_sol_types::Error> {
        match log.topics().first() {
            Some(&ForwarderCreated::SIGNATURE_HASH) => {
                ForwarderCreated::decode_log_data_validate(log).map(|event| {
                    Self::ForwarderCreated(DecodedForwarderCreated {
                        salt: event.salt,
                        forwarder: event.forwarder,
                        treasury: event.treasury,
                    })
                })
            }
            Some(&Flushed::SIGNATURE_HASH) => decode_flushed(log).map(Self::Flushed),
            Some(&FlushFailed::SIGNATURE_HASH) => decode_flush_failed(log).map(Self::FlushFailed),
            _ => Err(alloy_sol_types::Error::custom(
                "log is not a ForwarderFactory event",
            )),
        }
    }

    /// The forwarder the event is about.
    #[must_use]
    pub const fn forwarder(&self) -> Address {
        match self {
            Self::ForwarderCreated(event) => event.forwarder,
            Self::Flushed(event) => event.forwarder,
            Self::FlushFailed(event) => event.forwarder,
        }
    }
}

/// The signature topics of every factory event, for one log filter.
#[must_use]
pub const fn factory_event_signatures() -> [B256; 3] {
    [
        ForwarderCreated::SIGNATURE_HASH,
        Flushed::SIGNATURE_HASH,
        FlushFailed::SIGNATURE_HASH,
    ]
}

/// Encodes an ERC-20 `balanceOf` call.
#[must_use]
pub fn encode_balance_of(account: Address) -> Bytes {
    balanceOfCall { account }.abi_encode().into()
}

/// Encodes `ForwarderFactory.flush(treasury, salts, token)`.
#[must_use]
pub fn encode_flush(treasury: Address, salts: Vec<B256>, token: Address) -> Bytes {
    flushCall {
        treasury,
        salts,
        token,
    }
    .abi_encode()
    .into()
}

/// Decodes a `ForwarderFactory.Flushed` log.
pub fn decode_flushed(log: &LogData) -> Result<DecodedFlushed, alloy_sol_types::Error> {
    Flushed::decode_log_data_validate(log).map(|event| DecodedFlushed {
        salt: event.salt,
        forwarder: event.forwarder,
        token: event.token,
        treasury: event.treasury,
        amount: event.amount,
    })
}

/// Decodes a `ForwarderFactory.FlushFailed` log.
pub fn decode_flush_failed(log: &LogData) -> Result<DecodedFlushFailed, alloy_sol_types::Error> {
    FlushFailed::decode_log_data_validate(log).map(|event| DecodedFlushFailed {
        salt: event.salt,
        forwarder: event.forwarder,
        token: event.token,
        reason: event.reason,
    })
}

#[cfg(test)]
mod tests {
    use alloy_primitives::{LogData, address, b256};
    use alloy_sol_types::SolEvent;

    use super::*;

    #[test]
    fn round_trips_factory_calls_and_event() {
        let salt = b256!("1111111111111111111111111111111111111111111111111111111111111111");
        let token = address!("2222222222222222222222222222222222222222");
        let forwarder = address!("3333333333333333333333333333333333333333");
        let treasury = address!("4444444444444444444444444444444444444444");
        let call = encode_flush(treasury, vec![salt], token);
        let decoded = flushCall::abi_decode(&call).expect("flush calldata should decode");
        assert_eq!(decoded.treasury, treasury);
        assert_eq!(decoded.salts, vec![salt]);
        assert_eq!(decoded.token, token);

        let event = Flushed {
            salt,
            forwarder,
            token,
            treasury,
            amount: U256::from(42_u8),
        };
        let encoded = event.encode_log_data();
        let log = LogData::new(encoded.topics().to_vec(), encoded.data.clone())
            .expect("generated event topics are valid");
        assert_eq!(
            decode_flushed(&log).expect("event should decode"),
            DecodedFlushed {
                salt,
                forwarder,
                token,
                treasury,
                amount: U256::from(42_u8),
            }
        );

        let created = ForwarderCreated {
            salt,
            forwarder,
            treasury,
        }
        .encode_log_data();
        let log = LogData::new(created.topics().to_vec(), created.data.clone())
            .expect("generated event topics are valid");
        let decoded = FactoryEvent::decode(&log).expect("event should decode");
        assert_eq!(decoded.forwarder(), forwarder);
        assert_eq!(
            decoded,
            FactoryEvent::ForwarderCreated(DecodedForwarderCreated {
                salt,
                forwarder,
                treasury,
            })
        );

        let failed = FlushFailed {
            salt,
            forwarder,
            token,
            reason: Bytes::from_static(&[0xde, 0xad]),
        }
        .encode_log_data();
        let log = LogData::new(failed.topics().to_vec(), failed.data.clone())
            .expect("generated event topics are valid");
        assert_eq!(
            decode_flush_failed(&log).expect("event should decode"),
            DecodedFlushFailed {
                salt,
                forwarder,
                token,
                reason: Bytes::from_static(&[0xde, 0xad]),
            }
        );
    }
}
