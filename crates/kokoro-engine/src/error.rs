use kokoro_assets::AssetError;

/// Errors returned by the engine control API.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The engine or audio configuration is invalid.
    #[error("invalid configuration: {0}")]
    InvalidConfig(&'static str),
    /// The lock-free command queue is full.
    ///
    /// The audio thread is not draining commands fast enough or the queue size
    /// is too small. The command was not accepted.
    #[error("command queue full")]
    CommandQueueFull,
    /// The renderer has been destroyed.
    #[error("engine renderer is closed")]
    Closed,
    /// A fixed-capacity runtime resource cannot accept another entry.
    #[error("capacity exceeded: {0}")]
    CapacityExceeded(&'static str),
    /// An asset operation failed.
    #[error(transparent)]
    Asset(#[from] AssetError),
    /// No event with the requested name or id is registered.
    #[error("event not found: {0}")]
    EventNotFound(String),
    /// An event with the same name is already registered.
    #[error("event already registered: {0}")]
    DuplicateEvent(String),
    /// The event has no clips.
    #[error("event has no clips: {0}")]
    EmptyEvent(String),
    /// No bus with the requested id is registered.
    #[error("bus not found: {0}")]
    BusNotFound(String),
    /// No snapshot with the requested name exists.
    #[error("snapshot not found: {0}")]
    SnapshotNotFound(String),
    /// A bus with the same name is already registered.
    #[error("bus already registered: {0}")]
    DuplicateBus(String),
    /// The emitter pool is full.
    #[error("too many emitters")]
    TooManyEmitters,
    /// A value failed validation.
    #[error("invalid value: {0}")]
    InvalidValue(&'static str),
    /// A streaming session could not be created or decoded.
    #[error("streaming error: {0}")]
    Stream(String),
}

/// Convenience result alias.
pub type EngineResult<T> = Result<T, EngineError>;
