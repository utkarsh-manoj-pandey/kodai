//! Egress ledger, hash-chained audit log, and flight recorder.

#![forbid(unsafe_code)]

pub mod audit;

pub use audit::{
    read_audit_records, verify_audit_dir, AuditError, AuditEventKind, AuditLog, AuditRecord,
    AuditVerifyReport, GENESIS_HASH, MAX_AUDIT_FILE_BYTES,
};
