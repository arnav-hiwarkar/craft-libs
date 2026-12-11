//! The craft-audio AAC encoder as an [`AudioFactory`]: constant bitrate, as both apps use it today.

use std::sync::Arc;

use craft_audio::aac;
use craft_media::{CodecId, CodecParams};

use crate::caps::EngineId;
use crate::engine::{AudioEngine, AudioFactory, AudioPacket, AudioRequest, EncodeError};
use crate::registry::Registry;

/// AAC-LC access units cover this many samples per channel.
const AAC_FRAME: u32 = 1024;

pub(crate) fn register(registry: &mut Registry) {
    registry.register_audio(Arc::new(AacFactory { id: EngineId::new("ca.aac") }));
}

struct AacFactory {
    id: EngineId,
}

impl AudioFactory for AacFactory {
    fn engine(&self) -> &EngineId {
        &self.id
    }

    fn codec(&self) -> CodecId {
        CodecId::Aac
    }

    fn open(&self, request: &AudioRequest) -> Result<Box<dyn AudioEngine>, EncodeError> {
        let cfg = aac::EncoderConfig::cbr(request.sample_rate, request.channels as usize, request.bitrate_bps);
        let encoder = aac::Encoder::new(cfg).map_err(|e| EncodeError::Engine { engine: self.id.clone(), message: e.to_string() })?;
        Ok(Box::new(AacEngine { encoder, request: request.clone(), finished: false }))
    }
}

struct AacEngine {
    encoder: aac::Encoder,
    request: AudioRequest,
    finished: bool,
}

fn packets(units: Vec<Vec<u8>>) -> Vec<AudioPacket> {
    units.into_iter().map(|data| AudioPacket { data, samples: AAC_FRAME }).collect()
}

impl AudioEngine for AacEngine {
    fn encode(&mut self, planar: &[&[f32]]) -> Result<Vec<AudioPacket>, EncodeError> {
        if self.finished {
            return Err(EncodeError::Finished);
        }
        Ok(packets(self.encoder.encode(planar)))
    }

    fn finish(&mut self) -> Result<Vec<AudioPacket>, EncodeError> {
        if self.finished {
            return Err(EncodeError::Finished);
        }
        self.finished = true;
        Ok(packets(self.encoder.flush()))
    }

    fn codec_params(&self) -> CodecParams {
        CodecParams::new(CodecId::Aac)
            .with_tag(*b"mp4a")
            .with_sample_rate(self.request.sample_rate)
            .with_channels(self.request.channels as u16)
            .with_extradata(self.encoder.audio_specific_config())
    }

    fn priming(&self) -> u32 {
        self.encoder.priming_samples()
    }

    fn frame_size(&self) -> u32 {
        AAC_FRAME
    }
}
