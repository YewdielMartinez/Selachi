//! Errors of the Selachi side of the bridge.

use crate::codec::CodecError;

/// What can go wrong when talking to Dronte or starting the server pipe.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    /// Dronte's pipe does not exist: Dronte is not open.
    #[error("Dronte no está abierto")]
    DronteAbsent,
    /// Dronte did not answer before the deadline.
    #[error("Dronte no respondió a tiempo")]
    Timeout,
    /// Dronte closed the connection before answering.
    #[error("Dronte cerró la conexión")]
    Closed,
    /// Dronte answered with a protocol `error` message.
    #[error("Dronte respondió error {code}: {message}")]
    Remote { code: String, message: String },
    /// Dronte answered something unexpected.
    #[error("respuesta inesperada de Dronte: {0}")]
    UnexpectedReply(String),
    /// The line codec rejected a message.
    #[error(transparent)]
    Codec(#[from] CodecError),
    /// I/O failure on a pipe.
    #[error("error de E/S: {0}")]
    Io(#[from] std::io::Error),
    /// The server pipe could not be created (name taken, DACL, ...).
    #[error("no se pudo abrir la tubería {path}: {source}")]
    Start {
        path: String,
        #[source]
        source: std::io::Error,
    },
}
