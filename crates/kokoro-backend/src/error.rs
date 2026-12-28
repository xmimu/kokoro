use kokoro_types::AudioConfig;

/// Errors returned by audio backends.
#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    /// No default output device is available.
    #[error("no default output device")]
    NoOutputDevice,
    /// The device's default layout cannot be rendered by the mono/stereo engine.
    #[error("default output has {0} channels; Kokoro supports only mono (1) or stereo (2)")]
    UnsupportedChannelCount(u16),
    /// The device does not support the requested engine format.
    #[error(
        "output config mismatch: engine wants {} Hz / {} ch, device default is {} Hz / {} ch",
        engine.sample_rate,
        engine.channels,
        device_sample_rate,
        device_channels
    )]
    ConfigMismatch {
        /// Engine audio configuration.
        engine: AudioConfig,
        /// Default device sample rate.
        device_sample_rate: u32,
        /// Default device channel count.
        device_channels: u16,
    },
    /// The device uses a sample format this backend cannot convert to.
    #[error("unsupported sample format: {0}")]
    UnsupportedSampleFormat(String),
    /// WAV encoding failed.
    #[error("wav error: {0}")]
    Wav(#[from] hound::Error),
    /// File I/O failed.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// CPAL backend error.
    #[cfg(feature = "cpal")]
    #[error("audio device error: {0}")]
    Cpal(#[from] cpal::Error),
}
