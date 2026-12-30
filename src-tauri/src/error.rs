/// Single error type returned by every Tauri command.
///
/// Serialized as its display string for the frontend; richer structured
/// errors (per-field validation, Tally response details) can be added as
/// variants with data once the business rules land.
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("CSV parse error: {0}")]
    Csv(#[from] csv::Error),

    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("HTTP error talking to Tally: {0}")]
    Http(#[from] reqwest::Error),

    #[error("Tally rejected the request: {0}")]
    Tally(String),

    /// The corporate-actions market-data API (BharatStock) failed or refused.
    #[error("market data: {0}")]
    MarketData(String),

    /// The Sources link (mailed statements and contract notes) failed or refused.
    #[error("Sources: {0}")]
    Sources(String),

    #[error("authentication error: {0}")]
    Auth(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("not implemented yet: {0}")]
    NotImplemented(&'static str),
}

impl serde::Serialize for Error {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}
