//! Compatibility names for the unified instance-scoped anomaly detector.

pub use crate::anomaly::{
    Anomaly as LeakAlert, AnomalyDetector as LeakDetector, AnomalyKind as LeakKind,
};
