use std::collections::VecDeque;

pub struct ProcessingQueue<T> {
    jobs: VecDeque<T>,
    paused: bool,
    worker_active: bool,
}

impl<T> Default for ProcessingQueue<T> {
    fn default() -> Self {
        Self {
            jobs: VecDeque::new(),
            paused: false,
            worker_active: false,
        }
    }
}

impl<T> ProcessingQueue<T> {
    pub fn enqueue(&mut self, job: T) -> bool {
        self.jobs.push_back(job);
        self.start_worker()
    }

    pub fn set_paused(&mut self, paused: bool) -> bool {
        self.paused = paused;
        self.start_worker()
    }

    pub fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        self.jobs.retain(keep);
    }

    fn start_worker(&mut self) -> bool {
        if self.worker_active || self.paused || self.jobs.is_empty() {
            return false;
        }
        self.worker_active = true;
        true
    }

    pub fn next_job(&mut self) -> Option<T> {
        if !self.paused {
            if let Some(job) = self.jobs.pop_front() {
                return Some(job);
            }
        }
        self.worker_active = false;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::ProcessingQueue;

    #[test]
    fn only_transcripts_wait_for_recording_and_each_lane_keeps_its_order() {
        let mut transcripts = ProcessingQueue::default();
        let mut speakers = ProcessingQueue::default();
        assert!(transcripts.enqueue("earlier transcript"));
        assert_eq!(transcripts.next_job(), Some("earlier transcript"));
        assert!(!transcripts.set_paused(true));
        assert!(!transcripts.enqueue("recording transcript"));
        assert!(!transcripts.enqueue("next import"));

        assert!(speakers.enqueue("speaker retry"));
        assert_eq!(speakers.next_job(), Some("speaker retry"));
        assert!(!speakers.enqueue("next speaker analysis"));
        assert_eq!(transcripts.next_job(), None);

        assert!(transcripts.set_paused(false));
        assert_eq!(transcripts.next_job(), Some("recording transcript"));
        assert_eq!(speakers.next_job(), Some("next speaker analysis"));
        assert_eq!(transcripts.next_job(), Some("next import"));
        assert_eq!(transcripts.next_job(), None);
        assert_eq!(speakers.next_job(), None);
    }

    #[test]
    fn removing_a_pending_job_keeps_the_remaining_order() {
        let mut queue = ProcessingQueue::default();
        assert!(queue.enqueue("first"));
        assert!(!queue.enqueue("deleted"));
        assert!(!queue.enqueue("last"));

        queue.retain(|job| *job != "deleted");

        assert_eq!(queue.next_job(), Some("first"));
        assert_eq!(queue.next_job(), Some("last"));
        assert_eq!(queue.next_job(), None);
    }
}
