//! The per-job ExportReport v1 produced by the exporter.

use serde::{Serialize, Serializer};
use std::time::Duration;

/// The report for one export, including the reasoning behind encoder selection.
///
/// The bench adapter supplies the app, environment and queue envelope for the
/// canonical CCA report.
#[derive(Clone, Debug, Serialize)]
pub struct ExportReport {
    schema: &'static str,
    /// Selected encoder and the declines that preceded it.
    pub engine: EngineSelection,
    /// Busy time observed in each export stage.
    pub stages: StageTimings,
}

impl ExportReport {
    /// Create a v1 report for one export job.
    pub fn new(engine: EngineSelection, stages: StageTimings) -> Self {
        Self { schema: "craft.export-job/v1", engine, stages }
    }
}

/// What ran and why, including eligible engines that declined the job.
#[derive(Clone, Debug, Serialize)]
pub struct EngineSelection {
    /// Stable identifier for the encoder that ran.
    pub encoder: String,
    /// Why this encoder was selected.
    pub reason: String,
    /// Declines in selection order. An empty list means no declines.
    pub declines: Vec<EngineDecline>,
}

/// One engine considered for the job but unable to take it.
#[derive(Clone, Debug, Serialize)]
pub struct EngineDecline {
    /// Stable identifier for the declined engine.
    pub engine: String,
    /// Why this engine declined the job.
    pub reason: String,
}

/// Busy durations may overlap. An unmeasured stage serializes as null.
#[derive(Clone, Debug, Default, Serialize)]
pub struct StageTimings {
    /// Rendering.
    #[serde(serialize_with = "seconds")]
    pub render_seconds: Option<Duration>,
    /// Encoding.
    #[serde(serialize_with = "seconds")]
    pub encode_seconds: Option<Duration>,
    /// Output writing and muxing.
    #[serde(serialize_with = "seconds")]
    pub write_seconds: Option<Duration>,
    /// Combined encoding and writing when measured together.
    #[serde(serialize_with = "seconds")]
    pub encode_write_seconds: Option<Duration>,
    /// Audio processing.
    #[serde(serialize_with = "seconds")]
    pub audio_seconds: Option<Duration>,
}

fn seconds<S: Serializer>(duration: &Option<Duration>, serializer: S) -> Result<S::Ok, S::Error> {
    duration.map(|duration| duration.as_secs_f64()).serialize(serializer)
}

#[cfg(test)]
mod tests {
    use super::{EngineDecline, EngineSelection, ExportReport, StageTimings};
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn v1_report_preserves_order_and_distinguishes_unknown_from_zero() -> serde_json::Result<()> {
        let report = ExportReport::new(
            EngineSelection {
                encoder: "software".into(),
                reason: "available for this profile".into(),
                declines: vec![
                    EngineDecline { engine: "device-a".into(), reason: "profile unsupported".into() },
                    EngineDecline { engine: "device-b".into(), reason: "device busy".into() },
                ],
            },
            StageTimings { write_seconds: Some(Duration::ZERO), ..StageTimings::default() },
        );
        let encoded = serde_json::to_value(report)?;
        assert_eq!(encoded["schema"], "craft.export-job/v1");
        assert_eq!(encoded["engine"]["reason"], "available for this profile");
        assert_eq!(
            encoded["engine"]["declines"],
            json!([
                {"engine": "device-a", "reason": "profile unsupported"},
                {"engine": "device-b", "reason": "device busy"}
            ])
        );
        assert!(encoded["stages"]["encode_seconds"].is_null());
        assert_eq!(encoded["stages"]["write_seconds"], 0.0);
        Ok(())
    }
}
