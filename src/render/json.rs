use crate::sampler::Snapshot;
pub fn line(s: &Snapshot) -> String {
    serde_json::to_string(s).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
}
