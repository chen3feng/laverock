//! Qwen3-TTS (12 Hz, multi-codebook AR) on audio.cpp's `qwen3_tts` family.
//!
//! Three checkpoints map to three request shapes:
//!   clone         Base model; conditions on a reference clip (transcript optional)
//!   custom_voice  CustomVoice model; nine preset speakers, optional instruction
//!   voice_design  VoiceDesign model; the voice comes from the instruction

use std::process::Command;

use serde_json::json;

use crate::i18n::{self, Key};
use crate::{CoreError, Result, SynthRequest};

use super::super::{AudioCppEngine, FamilyResident};

/// Characters per autoregressive pass. The model drifts into a near-silent
/// loop when a single request is much longer (the Python runner uses the
/// same 400-character bound); audio.cpp stitches the chunks back together.
const TEXT_CHUNK_CHARS: i64 = 400;
/// Fallback when a request omits the speaker; CustomVoice ships nine.
const DEFAULT_SPEAKER: &str = "Ryan";
/// audio.cpp samples at temperature 0.9 / top-k 50 by default. Each segment
/// is a separate request, so that much randomness lets the timbre drift
/// between paragraphs; the defaults here are still sampled but tighter.
const DEFAULT_TEMPERATURE: f64 = 0.8;
const DEFAULT_TOP_K: i64 = 30;
const DEFAULT_SUBTALKER_TEMPERATURE: f64 = 0.6;

impl AudioCppEngine {
    pub(crate) fn qwen3tts_validate(&self, req: &SynthRequest) -> Result<()> {
        match self.mode.as_str() {
            "clone" => {
                if req.prompt_samples.is_empty() {
                    return Err(CoreError::UserError(i18n::Message::new(
                        Key::QwenReferenceRequired,
                    )));
                }
            }
            "voice_design" => {
                if self.qwen3tts_instruct(req).is_none() {
                    return Err(CoreError::UserError(i18n::Message::new(
                        Key::VoiceDesignDescriptionRequired,
                    )));
                }
            }
            "custom_voice" => {}
            other => {
                return Err(CoreError::Load(format!(
                    "{}: unknown qwen3tts mode '{other}'",
                    self.id
                )))
            }
        }
        Ok(())
    }

    pub(crate) fn qwen3tts_task(&self, _req: &SynthRequest) -> &'static str {
        match self.mode.as_str() {
            "clone" => "clon",
            "voice_design" => "vdes",
            _ => "tts",
        }
    }

    fn qwen3tts_speaker(&self, req: &SynthRequest) -> String {
        self.param_str(req, "speaker", DEFAULT_SPEAKER)
    }

    fn qwen3tts_instruct(&self, req: &SynthRequest) -> Option<String> {
        req.params
            .get("instruct")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    }

    pub(crate) fn qwen3tts_options(&self, req: &SynthRequest, cmd: &mut Command) -> Result<()> {
        match self.mode.as_str() {
            "custom_voice" => {
                cmd.arg("--speaker").arg(self.qwen3tts_speaker(req));
                if let Some(instruct) = self.qwen3tts_instruct(req) {
                    cmd.arg("--instruct").arg(instruct);
                }
            }
            "voice_design" => {
                // Validation guarantees one is present.
                let instruct = self.qwen3tts_instruct(req).unwrap_or_default();
                cmd.arg("--instruct").arg(instruct);
            }
            "clone" => {
                // The transcript is only used when the voice layer has one;
                // the audio alone drives the clone otherwise.
                match self.prompt_text(req) {
                    Some(text) => {
                        cmd.arg("--reference-text").arg(text);
                    }
                    None => {
                        cmd.arg("--request-option").arg("x_vector_only_mode=true");
                    }
                }
            }
            _ => {}
        }
        if let Some(code) = self.language_tag(req).filter(|c| c != "auto") {
            cmd.arg("--language").arg(code);
        }
        let chunk = self
            .param_i64(req, "text_chunk_size", TEXT_CHUNK_CHARS)
            .clamp(100, 600);
        cmd.arg("--text-chunk-size").arg(chunk.to_string());
        // The codec samplers are per-request options on this family.
        cmd.arg("--request-option")
            .arg(format!("temperature={}", self.sampling_temperature(req)));
        cmd.arg("--request-option")
            .arg(format!("top_k={}", self.sampling_top_k(req)));
        cmd.arg("--request-option").arg(format!(
            "subtalker_temperature={}",
            self.subtalker_temperature(req)
        ));
        Ok(())
    }

    fn sampling_temperature(&self, req: &SynthRequest) -> f64 {
        self.param_f64(req, "temperature", DEFAULT_TEMPERATURE)
            .clamp(0.01, 2.0)
    }

    fn sampling_top_k(&self, req: &SynthRequest) -> i64 {
        self.param_i64(req, "top_k", DEFAULT_TOP_K).clamp(0, 200)
    }

    fn subtalker_temperature(&self, req: &SynthRequest) -> f64 {
        self.param_f64(req, "subtalker_temperature", DEFAULT_SUBTALKER_TEMPERATURE)
            .clamp(0.01, 2.0)
    }

    pub(crate) fn qwen3tts_resident(&self, req: &SynthRequest) -> Result<FamilyResident> {
        let mut plan = FamilyResident::new();
        match self.mode.as_str() {
            "custom_voice" => {
                plan.options
                    .insert("voice_id".into(), json!(self.qwen3tts_speaker(req)));
                if let Some(instruct) = self.qwen3tts_instruct(req) {
                    plan.options.insert("instruct".into(), json!(instruct));
                }
            }
            "voice_design" => {
                let instruct = self.qwen3tts_instruct(req).unwrap_or_default();
                plan.options.insert("instruct".into(), json!(instruct));
            }
            "clone" => match self.prompt_text(req) {
                Some(text) => plan.reference_text = Some(text.to_string()),
                None => {
                    plan.options
                        .insert("x_vector_only_mode".into(), json!(true));
                }
            },
            _ => {}
        }
        if let Some(code) = self.language_tag(req).filter(|c| c != "auto") {
            plan.options.insert("language".into(), json!(code));
        }
        let chunk = self
            .param_i64(req, "text_chunk_size", TEXT_CHUNK_CHARS)
            .clamp(100, 600);
        plan.options.insert("text_chunk_size".into(), json!(chunk));
        plan.options
            .insert("temperature".into(), json!(self.sampling_temperature(req)));
        plan.options
            .insert("top_k".into(), json!(self.sampling_top_k(req)));
        plan.options.insert(
            "subtalker_temperature".into(),
            json!(self.subtalker_temperature(req)),
        );
        Ok(plan)
    }

    pub(crate) fn qwen3tts_server_tasks(&self) -> Vec<&'static str> {
        vec![match self.mode.as_str() {
            "clone" => "clon",
            "voice_design" => "vdes",
            _ => "tts",
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn engine(mode: &str) -> (PathBuf, AudioCppEngine) {
        let dir = std::env::temp_dir().join(format!(
            "laverock-qwen3tts-test-{mode}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fake.gguf"), b"x").unwrap();
        std::fs::write(dir.join("fake_cli.exe"), b"x").unwrap();
        let manifest: crate::Manifest = serde_json::from_value(serde_json::json!({
            "id": "qwen3tts-audiocpp",
            "kind": "qwen3tts",
            "name": "test",
            "qwen3tts": {
                "binary": "fake_cli.exe",
                "model": "fake.gguf",
                "backend": "cpu",
                "mode": mode
            }
        }))
        .expect("manifest");
        let engine = AudioCppEngine::build(&dir, &manifest, super::super::super::Family::Qwen3Tts)
            .expect("engine");
        (dir, engine)
    }

    fn request(params: &[(&str, serde_json::Value)]) -> SynthRequest {
        let mut map = std::collections::BTreeMap::new();
        for (key, value) in params {
            map.insert((*key).to_string(), value.clone());
        }
        SynthRequest {
            text: "hello".into(),
            prompt_text: None,
            prompt_samples: Vec::new(),
            prompt_sr: 24_000,
            speed: 1.0,
            num_steps: 10,
            params: map,
            input_samples: Vec::new(),
            input_sr: 0,
            progress: None,
            audio: None,
            segment_cache: None,
            control: Default::default(),
        }
    }

    fn cli_args(engine: &AudioCppEngine, req: &SynthRequest) -> Vec<String> {
        let mut cmd = Command::new("fake");
        engine.qwen3tts_options(req, &mut cmd).expect("options");
        cmd.get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn custom_voice_maps_speaker_and_instruction() {
        let (dir, engine) = engine("custom_voice");
        let req = request(&[
            ("speaker", serde_json::json!("Vivian")),
            ("instruct", serde_json::json!("Very happy.")),
            ("language", serde_json::json!("zh")),
        ]);
        assert_eq!(engine.qwen3tts_task(&req), "tts");
        let args = cli_args(&engine, &req);
        assert!(args.windows(2).any(|w| w == ["--speaker", "Vivian"]));
        assert!(args.windows(2).any(|w| w == ["--instruct", "Very happy."]));
        assert!(args.windows(2).any(|w| w == ["--language", "zh"]));
        assert!(args.windows(2).any(|w| w == ["--text-chunk-size", "400"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--request-option", "temperature=0.8"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--request-option", "top_k=30"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--request-option", "subtalker_temperature=0.6"]));

        let plan = engine.qwen3tts_resident(&req).expect("resident");
        assert_eq!(
            plan.options.get("temperature").and_then(|v| v.as_f64()),
            Some(0.8)
        );
        assert_eq!(plan.options.get("top_k").and_then(|v| v.as_i64()), Some(30));
        assert_eq!(
            plan.options
                .get("subtalker_temperature")
                .and_then(|v| v.as_f64()),
            Some(0.6)
        );
        assert_eq!(
            plan.options.get("voice_id").and_then(|v| v.as_str()),
            Some("Vivian")
        );
        assert_eq!(
            plan.options.get("instruct").and_then(|v| v.as_str()),
            Some("Very happy.")
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn custom_voice_defaults_to_a_preset_speaker() {
        let (dir, engine) = engine("custom_voice");
        let req = request(&[]);
        let args = cli_args(&engine, &req);
        assert!(args.windows(2).any(|w| w == ["--speaker", DEFAULT_SPEAKER]));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn sampling_overrides_reach_both_paths() {
        let (dir, engine) = engine("custom_voice");
        let req = request(&[
            ("temperature", serde_json::json!(0.6)),
            ("top_k", serde_json::json!(20)),
            ("subtalker_temperature", serde_json::json!(0.5)),
        ]);
        let args = cli_args(&engine, &req);
        assert!(args
            .windows(2)
            .any(|w| w == ["--request-option", "temperature=0.6"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--request-option", "top_k=20"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--request-option", "subtalker_temperature=0.5"]));

        let plan = engine.qwen3tts_resident(&req).expect("resident");
        assert_eq!(
            plan.options.get("temperature").and_then(|v| v.as_f64()),
            Some(0.6)
        );
        assert_eq!(plan.options.get("top_k").and_then(|v| v.as_i64()), Some(20));
        assert_eq!(
            plan.options
                .get("subtalker_temperature")
                .and_then(|v| v.as_f64()),
            Some(0.5)
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn voice_design_needs_an_instruction() {
        let (dir, engine) = engine("voice_design");
        let req = request(&[]);
        assert!(engine.qwen3tts_validate(&req).is_err());
        let req = request(&[("instruct", serde_json::json!("A warm narrator"))]);
        assert_eq!(engine.qwen3tts_task(&req), "vdes");
        let args = cli_args(&engine, &req);
        assert!(args
            .windows(2)
            .any(|w| w == ["--instruct", "A warm narrator"]));
        assert!(!args.iter().any(|a| a == "--speaker"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn clone_needs_a_reference_and_uses_voice_only_without_transcript() {
        let (dir, engine) = engine("clone");
        let mut req = request(&[]);
        assert!(engine.qwen3tts_validate(&req).is_err());

        req.prompt_samples = vec![0.1; 24_000];
        assert!(engine.qwen3tts_validate(&req).is_ok());
        assert_eq!(engine.qwen3tts_task(&req), "clon");
        let args = cli_args(&engine, &req);
        assert!(args
            .windows(2)
            .any(|w| w == ["--request-option", "x_vector_only_mode=true"]));

        req.prompt_text = Some("ref words".into());
        let args = cli_args(&engine, &req);
        assert!(args
            .windows(2)
            .any(|w| w == ["--reference-text", "ref words"]));
        std::fs::remove_dir_all(dir).ok();
    }
}
