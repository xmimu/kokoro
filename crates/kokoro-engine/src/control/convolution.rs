use super::{BusId, EngineControl, EngineError, EngineResult};
use kokoro_dsp::ConvolutionReverb;

impl EngineControl {
    /// Compile a wet-only mono or stereo interleaved impulse response on
    /// the calling thread. The engine does not retain or resample the PCM.
    /// Returns the bus effect index for bypass automation.
    pub fn add_convolution_reverb(
        &self,
        bus: BusId,
        ir: &[f32],
        channels: u16,
        sample_rate: u32,
    ) -> EngineResult<usize> {
        if self.audio_config().sample_rate != sample_rate {
            return Err(EngineError::InvalidValue(
                "IR sample rate must match engine",
            ));
        }
        let effect = ConvolutionReverb::new(ir, channels)
            .ok_or(EngineError::InvalidValue("invalid convolution response"))?;
        self.add_bus_effect_with_id(bus, Box::new(effect))
    }
}
