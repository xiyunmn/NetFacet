//! Supervise long-lived workers, including the query thread joined by the writer.
use super::Runtime;

impl Runtime {
    pub(crate) fn finished_worker(&self) -> Option<&'static str> {
        [
            ("storage writer", &self.writer),
            ("sampler", &self.sampler),
            ("aggregator", &self.aggregate),
            ("management coordinator", &self.coordinator),
        ]
        .into_iter()
        .find_map(|(name, handle)| handle.as_ref()?.is_finished().then_some(name))
        .or_else(|| {
            self.shared
                .storage
                .query_worker_finished()
                .then_some("storage query")
        })
    }
}
