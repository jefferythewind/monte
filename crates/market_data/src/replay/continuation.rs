use super::ChainPosition;
use std::any::Any;

/// Parser state for one instrument in a continuous replay. The instrument (and
/// therefore the concrete state type) never changes during the stream's life.
#[derive(Default)]
pub(crate) struct ReplayContinuation {
    pub initialized: bool,
    book: Option<Box<dyn Any + Send>>,
    /// The chain position replay has delivered through, events and recorder
    /// snapshots alike, for venues that place snapshots by it.
    delivered: Option<ChainPosition>,
}

impl ReplayContinuation {
    pub fn book<T: Default + Send + 'static>(&mut self) -> &mut T {
        self.book
            .get_or_insert_with(|| Box::<T>::default())
            .downcast_mut()
            .expect("one parser state type per replay instrument")
    }

    /// The parser state and the chain position delivered through.
    pub(super) fn state<T: Default + Send + 'static>(
        &mut self,
    ) -> (&mut T, &mut Option<ChainPosition>) {
        let book = self
            .book
            .get_or_insert_with(|| Box::<T>::default())
            .downcast_mut()
            .expect("one parser state type per replay instrument");
        (book, &mut self.delivered)
    }
}
