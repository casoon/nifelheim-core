//! Abnahmewerkzeug (ADR 0005): Offline-Lauf, Medienprüfung, Szenarien.

pub mod export;
pub mod import;
pub mod media;
pub mod offline;
pub mod video;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0} nicht gefunden")]
    Missing(&'static str),
    #[error("Offline-Sperre wirkt nicht: {0}")]
    NotOffline(String),
    #[error("Kommando fehlgeschlagen: {0}")]
    Command(String),
    #[error("ungültige Ausgabe: {0}")]
    Parse(String),
    #[error("E/A: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;
