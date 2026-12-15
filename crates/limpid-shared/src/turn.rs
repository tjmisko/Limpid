/// One prompt and the agent's response to it, whichever agent it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub prompt: String,
    pub response: String,
    /// When the response was written, as the transcript records it (RFC 3339).
    /// `None` when the source has no times.
    pub at: Option<String>,
}
