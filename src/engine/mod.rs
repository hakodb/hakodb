#[allow(clippy::module_inception)]
pub mod engine;

pub mod softdel;

/// Legacy field-id stores must answer every query shape a v5 store answers.
#[cfg(test)]
mod legacy_field_id_parity;

pub use engine::{
    AccessOp, AuditEntry, BatchMutation, ChangeEvent, ChangeKind, ExplainReport, Hako,
    IndexSchema, QuiescenceStatus, RetryPolicy, SecurityRule, SerializableTransaction,
    TraverseHit, Transaction,
};
