use super::{
    Arc, AtomicBool, MediaError, MediaEvent, Ordering, PeakJobStart, PoisonError, ThumbJobStart,
    TimelineMediaService, spawn_peaks_level_generation_cancellable,
    spawn_thumbnail_batch_cancellable,
};

impl TimelineMediaService {
    pub(crate) fn enqueue_visible(
        &self,
        peak_jobs: Vec<PeakJobStart>,
        thumb_jobs: Vec<ThumbJobStart>,
    ) {
        for job in peak_jobs {
            let inner = Arc::clone(&self.inner);
            let batch_id = job.batch_id;

            let jobs = self.jobs.clone();
            let token = Arc::new(AtomicBool::new(false));
            let id = jobs.start(
                crate::protocol::jobs::JobKind::Peaks,
                job.request.asset.relative_path.clone(),
                Some(Arc::clone(&token)),
            );
            let started = spawn_peaks_level_generation_cancellable(
                job.request,
                Arc::clone(&token),
                move |result| {
                    jobs.finish(id, result.as_ref().err().map(ToString::to_string));
                    let result = if token.load(Ordering::Acquire) {
                        Err(MediaError::Other("Cancelled".into()))
                    } else {
                        result
                    };
                    inner.push_event(MediaEvent::Peaks { batch_id, result });
                },
            );

            if !started {
                self.jobs.finish(id, Some("Queue full".into()));

                let mut state = self
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                state.peak_job_not_started(job.batch_id, &job.pending_key);
            }
        }

        for job in thumb_jobs {
            let inner = Arc::clone(&self.inner);
            let batch_id = job.batch_id;

            let jobs = self.jobs.clone();
            let token = Arc::new(AtomicBool::new(false));
            let id = jobs.start(
                crate::protocol::jobs::JobKind::Thumbnails,
                job.req.asset.relative_path.clone(),
                Some(Arc::clone(&token)),
            );

            match spawn_thumbnail_batch_cancellable(job.req, token, move |result| {
                jobs.finish(id, result.as_ref().err().map(ToString::to_string));
                inner.push_event(MediaEvent::Thumbnails { batch_id, result });
            }) {
                Ok(handle) => {
                    let mut state = self
                        .inner
                        .state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);

                    if let Err(handle) = state.attach_thumbnail_handle(batch_id, handle) {
                        handle.cancel();
                    }
                }
                Err(error) => {
                    self.jobs.finish(id, Some(error.to_string()));
                    tracing::debug!(%error, "could not enqueue thumbnail batch");

                    let mut state = self
                        .inner
                        .state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    state.discard_thumbnail_batch(batch_id);
                }
            }
        }
    }
}
