//! What happens after the event loop ends, in the order every front end must keep.

/// One method per step; the ones a front end has nothing for keep their default.
pub trait ShutdownSteps {
    /// The Area outline must not outlive the event loop.
    fn hide_outline(&mut self) {}
    /// The camera goes off.
    fn stop_overlays(&mut self) {}
    fn save_settings(&mut self);
    /// Tells a running export, agent job, model download or transcript to stop, runs `inner`, then waits for them
    /// (at most 5 s).
    fn around_jobs(&mut self, inner: &mut dyn FnMut(&mut Self))
    where
        Self: Sized;
    /// Agent requests are refused and the pipe closed.
    fn refuse_agents(&mut self) {}
    fn stop_recorder(&mut self);
    fn stop_updater(&mut self) {}
    /// Drops what holds the recorder, so it is gone before an updated app starts and serves the pipe.
    fn release(&mut self) {}
}

/// Runs the steps. A relaunch into an updated exe comes after this, in each `main`.
pub fn shutdown<S: ShutdownSteps>(s: &mut S) {
    s.hide_outline();
    s.stop_overlays();
    s.save_settings();
    s.around_jobs(&mut |s| {
        s.refuse_agents();
        s.stop_recorder();
        s.stop_updater();
    });
    s.release();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log(Vec<&'static str>);

    impl ShutdownSteps for Log {
        fn hide_outline(&mut self) {
            self.0.push("outline");
        }
        fn stop_overlays(&mut self) {
            self.0.push("overlays");
        }
        fn save_settings(&mut self) {
            self.0.push("save");
        }
        fn around_jobs(&mut self, inner: &mut dyn FnMut(&mut Self)) {
            self.0.push("jobs-begin");
            inner(self);
            self.0.push("jobs-end");
        }
        fn refuse_agents(&mut self) {
            self.0.push("agents");
        }
        fn stop_recorder(&mut self) {
            self.0.push("recorder");
        }
        fn stop_updater(&mut self) {
            self.0.push("updater");
        }
        fn release(&mut self) {
            self.0.push("release");
        }
    }

    #[test]
    fn the_steps_run_in_the_documented_order() {
        let mut log = Log::default();
        shutdown(&mut log);
        assert_eq!(log.0, ["outline", "overlays", "save", "jobs-begin", "agents", "recorder", "updater", "jobs-end", "release"]);
    }
}
