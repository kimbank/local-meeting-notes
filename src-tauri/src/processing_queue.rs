use std::collections::VecDeque;

pub struct ProcessingQueue<T> {
    jobs: VecDeque<T>,
    recording: bool,
    worker_active: bool,
}

impl<T> Default for ProcessingQueue<T> {
    fn default() -> Self {
        Self {
            jobs: VecDeque::new(),
            recording: false,
            worker_active: false,
        }
    }
}

impl<T> ProcessingQueue<T> {
    pub fn enqueue(&mut self, job: T) -> bool {
        self.jobs.push_back(job);
        self.start_worker()
    }

    pub fn set_recording(&mut self, recording: bool) -> bool {
        self.recording = recording;
        self.start_worker()
    }

    fn start_worker(&mut self) -> bool {
        if self.worker_active || self.recording || self.jobs.is_empty() {
            return false;
        }
        self.worker_active = true;
        true
    }

    pub fn next_job(&mut self) -> Option<T> {
        if !self.recording {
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
    fn waits_for_recording_and_processes_jobs_in_order() {
        let mut queue = ProcessingQueue::default();
        assert!(queue.enqueue("running"));
        assert_eq!(queue.next_job(), Some("running"));
        assert!(!queue.set_recording(true));
        assert!(!queue.enqueue("speaker retry"));
        assert!(!queue.enqueue("final transcript"));
        assert_eq!(queue.next_job(), None);
        assert!(queue.set_recording(false));
        assert!(!queue.enqueue("next speaker analysis"));
        assert_eq!(queue.next_job(), Some("speaker retry"));
        assert_eq!(queue.next_job(), Some("final transcript"));
        assert_eq!(queue.next_job(), Some("next speaker analysis"));
        assert_eq!(queue.next_job(), None);
    }
}
