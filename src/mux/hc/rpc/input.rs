use super::*;

impl Socket {
    /// Keeps a server rejection separate from a failed exchange. Only the
    /// former can prove that hc refused input before typing it.
    pub(crate) fn call_raw(
        &self,
        method: &str,
        params: Value,
        budget: Budget,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Result<Value, Value>, MuxError> {
        let budget = self.budget.tighter(budget);
        let limits = Limits {
            poll_interval: POLL_INTERVAL,
            deadline: Instant::now() + timeout_duration(budget.timeout),
            stop: &self.stop,
            cancelled: cancelled.unwrap_or(&self.stop),
        };
        let mut connection = Connection::connect(&self.path, &limits)?;
        connection.call_raw(
            method,
            params,
            &limits,
            budget.max_output_bytes.min(FRAME_LIMIT),
        )
    }
}
