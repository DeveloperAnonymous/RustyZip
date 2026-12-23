use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustyzip_core::{Error, ExtractOptions, folder_named_after};

use crate::job::JobRequest;
use crate::running::Outcome;
use crate::text::{file_name, format_elapsed, pluralize};
use crate::verdict::Verdict;

#[derive(Clone, Copy)]
pub enum BatchKind {
    ExtractHere,
    ExtractTo,
    Test,
}

impl BatchKind {
    fn finished_verb(self) -> &'static str {
        match self {
            BatchKind::ExtractHere | BatchKind::ExtractTo => "extracted",
            BatchKind::Test => "tested without errors",
        }
    }

    fn plan(self, archive: PathBuf) -> Result<JobRequest, String> {
        let name = file_name(&archive);
        let destination = match self {
            BatchKind::Test => return Ok(JobRequest::Test { archive, password: None }),
            BatchKind::ExtractHere => archive.parent().map(Path::to_path_buf),
            BatchKind::ExtractTo => folder_named_after(&archive),
        };
        let destination = destination.ok_or_else(|| format!("{name}: there is no folder to extract it into"))?;

        Ok(JobRequest::Extract { archive, options: ExtractOptions::new(destination) })
    }
}

pub struct Batch {
    waiting: VecDeque<Result<JobRequest, String>>,
    total: usize,
    succeeded: usize,
    finished_verb: &'static str,
    /// The time the jobs took, without the time spent waiting for answers.
    elapsed: Duration,
    pub failures: Vec<String>,
    pub warnings: Vec<String>,
}

impl Batch {
    pub fn of_one() -> Self {
        Self {
            waiting: VecDeque::new(),
            total: 1,
            succeeded: 0,
            finished_verb: "",
            elapsed: Duration::ZERO,
            failures: Vec::new(),
            warnings: Vec::new(),
        }
    }

    pub fn plan(kind: BatchKind, archives: Vec<PathBuf>) -> io::Result<Self> {
        let archives: io::Result<Vec<PathBuf>> = archives.iter().map(std::path::absolute).collect();
        let waiting: VecDeque<_> = archives?.into_iter().map(|archive| kind.plan(archive)).collect();

        Ok(Self { total: waiting.len(), waiting, finished_verb: kind.finished_verb(), ..Self::of_one() })
    }

    pub fn holds_several(&self) -> bool {
        self.total > 1
    }

    pub fn describe_position(&self) -> String {
        format!("Archive {} of {}", self.total - self.waiting.len(), self.total)
    }

    pub fn take_next(&mut self) -> Option<JobRequest> {
        while let Some(planned) = self.waiting.pop_front() {
            match planned {
                Ok(request) => return Some(request),
                Err(failure) => self.failures.push(failure),
            }
        }

        None
    }

    pub fn record(&mut self, outcome: &Outcome) {
        let archive = file_name(outcome.request.archive());
        self.elapsed += outcome.elapsed;
        self.warnings.extend(outcome.warnings.iter().map(|warning| format!("{archive}: {warning}")));

        match &outcome.error {
            None => self.succeeded += 1,
            Some(Error::Cancelled) => self.stop_at(&archive),
            Some(error) => self.failures.push(format!("{archive}: {error}")),
        }
    }

    pub fn stop_at_prompt(&mut self) {
        self.failures.push(format!("{}: cancelled at the prompt", self.describe_position()));
        self.skip_waiting();
    }

    fn stop_at(&mut self, archive: &str) {
        self.failures.push(format!("{archive}: cancelled"));
        self.skip_waiting();
    }

    fn skip_waiting(&mut self) {
        if !self.waiting.is_empty() {
            self.failures.push(format!("{} not started", pluralize(self.waiting.len(), "archive")));
        }

        self.waiting.clear();
    }

    fn succeeded_fully(&self) -> bool {
        self.succeeded == self.total
    }

    pub fn verdict(&self) -> Verdict {
        match (self.succeeded_fully(), self.warnings.is_empty()) {
            (false, _) => Verdict::Failed,
            (true, false) => Verdict::HasWarnings,
            (true, true) => Verdict::Complete,
        }
    }

    pub fn describe_result(&self) -> String {
        let archives = pluralize(self.total, "archive");

        match self.succeeded_fully() {
            true => format!("{archives} {}", self.finished_verb),
            false => format!("{} of {archives} {}", self.succeeded, self.finished_verb),
        }
    }

    pub fn describe_course(&self) -> String {
        let elapsed = format_elapsed(self.elapsed);

        match self.warnings.len() {
            0 => format!("in {elapsed}"),
            count => format!("in {elapsed}, with {}", pluralize(count, "warning")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::ended_extraction;

    fn two_archives() -> Batch {
        Batch::plan(BatchKind::ExtractTo, vec![PathBuf::from("a.7z"), PathBuf::from("b.7z")]).unwrap()
    }

    #[test]
    fn a_batch_takes_as_long_as_its_jobs() {
        let mut batch = two_archives();

        batch.record(&ended_extraction(None, Vec::new()));
        batch.record(&ended_extraction(None, Vec::new()));

        assert_eq!(batch.verdict(), Verdict::Complete);
        assert_eq!(batch.describe_course(), "in 1.0 s");
    }

    #[test]
    fn warnings_name_their_archive() {
        let mut batch = two_archives();

        batch.record(&ended_extraction(None, vec!["device: skipped".to_string()]));
        batch.record(&ended_extraction(None, Vec::new()));

        assert_eq!(batch.verdict(), Verdict::HasWarnings);
        assert_eq!(batch.warnings, ["sample.7z: device: skipped"]);
        assert_eq!(batch.describe_course(), "in 1.0 s, with 1 warning");
    }

    #[test]
    fn an_incomplete_archive_spoils_the_batch() {
        let mut batch = two_archives();

        batch.record(&ended_extraction(None, Vec::new()));
        batch.record(&ended_extraction(Some(Error::Incomplete(1)), vec!["b.txt: access denied".to_string()]));

        assert_eq!(batch.verdict(), Verdict::Failed);
        assert_eq!(batch.describe_result(), "1 of 2 archives extracted");
    }
}
