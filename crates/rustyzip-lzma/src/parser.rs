use crate::model::{Model, Step};

/// Decides how to encode the bytes ahead.
pub(crate) trait Parser {
    /// The next steps from `position` on: at least one, and all within the current stretch.
    fn plan(&mut self, model: &Model, position: usize) -> &[Step];

    /// What `plan` last returned.
    fn planned(&self) -> &[Step];

    fn note_taken(&mut self, step: Step);

    /// Called when the model was set back, so prices taken from it no longer hold.
    fn forget_prices(&mut self);
}
