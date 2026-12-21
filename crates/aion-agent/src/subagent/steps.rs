use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use aion_protocol::events::StepStatus;

use crate::output::{OutputSink, SubagentStepEvent};

/// Maximum number of tool steps whose `running`/`done`/`error` events are
/// emitted per sub-agent. Steps beyond this cap only increment `steps_total`.
pub(crate) const MAX_SUBAGENT_STEPS: u32 = 30;

/// Interval for flushing batched sub-agent step events (250–500 ms).
pub(crate) const STEP_BATCH_INTERVAL_MS: u64 = 250;

#[derive(Debug)]
struct TrackedCall {
    step_index: u32,
    tool_name: String,
    run_seq: u64,
    started: Instant,
}

#[derive(Default)]
struct TrackerState {
    active_run_seq: Option<u64>,
    inflight: HashMap<String, TrackedCall>,
    pending: VecDeque<SubagentStepEvent>,
}

/// Collects lightweight tool-call lifecycle steps for one background
/// sub-agent, coalescing updates per step and emitting them in batches.
///
/// Only tool name, status and timing metadata are stored; tool input, tool
/// output, and model text/thinking never enter this tracker.
pub(crate) struct SubagentStepTracker {
    subagent_id: String,
    output: Arc<dyn OutputSink>,
    run_seq: Arc<AtomicU64>,
    flush_interval: Duration,
    steps_total: AtomicU64,
    state: Mutex<TrackerState>,
}

impl SubagentStepTracker {
    pub(crate) fn new(
        subagent_id: String,
        output: Arc<dyn OutputSink>,
        run_seq: Arc<AtomicU64>,
        flush_interval: Duration,
    ) -> Self {
        Self {
            subagent_id,
            output,
            run_seq,
            flush_interval,
            steps_total: AtomicU64::new(0),
            state: Mutex::new(TrackerState::default()),
        }
    }

    pub(crate) fn flush_interval(&self) -> Duration {
        self.flush_interval
    }

    /// Total tool steps started by this sub-agent across all runs, including
    /// steps beyond [`MAX_SUBAGENT_STEPS`] that are not emitted.
    pub(crate) fn steps_total(&self) -> u64 {
        self.steps_total.load(Ordering::Acquire)
    }

    fn lock_state(&self) -> MutexGuard<'_, TrackerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn on_tool_call(&self, call_id: &str, tool_name: &str) {
        let total = self.steps_total.fetch_add(1, Ordering::AcqRel) + 1;
        let run_seq = self.run_seq.load(Ordering::Acquire);
        let mut state = self.lock_state();
        if state.active_run_seq != Some(run_seq) {
            // Calls still tracked from a previous run were cancelled when that
            // run ended; drop them so their results stay unemitted.
            state.inflight.clear();
            state.active_run_seq = Some(run_seq);
        }
        if total > u64::from(MAX_SUBAGENT_STEPS) {
            return;
        }
        let step_index = total as u32;
        let now = Instant::now();
        state.inflight.insert(
            call_id.to_string(),
            TrackedCall {
                step_index,
                tool_name: tool_name.to_string(),
                run_seq,
                started: now,
            },
        );
        Self::enqueue(
            &mut state.pending,
            SubagentStepEvent {
                subagent_id: self.subagent_id.clone(),
                run_seq,
                step_index,
                call_id: call_id.to_string(),
                tool_name: tool_name.to_string(),
                status: StepStatus::Running,
                elapsed_ms: None,
            },
        );
    }

    pub(crate) fn on_tool_result(&self, call_id: &str, is_error: bool) {
        let record = {
            let mut state = self.lock_state();
            state.inflight.remove(call_id)
        };
        let Some(record) = record else {
            return;
        };
        let elapsed_ms = u64::try_from(record.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let status = if is_error { StepStatus::Error } else { StepStatus::Done };
        let event = SubagentStepEvent {
            subagent_id: self.subagent_id.clone(),
            run_seq: record.run_seq,
            step_index: record.step_index,
            call_id: call_id.to_string(),
            tool_name: record.tool_name,
            status,
            elapsed_ms: Some(elapsed_ms),
        };
        let mut state = self.lock_state();
        Self::enqueue(&mut state.pending, event);
    }

    /// Coalesce updates for the same step index: the latest state wins, so a
    /// fast `running` → `done` transition emits one completed event.
    fn enqueue(pending: &mut VecDeque<SubagentStepEvent>, event: SubagentStepEvent) {
        if let Some(existing) = pending.iter_mut().find(|item| item.step_index == event.step_index) {
            *existing = event;
        } else {
            pending.push_back(event);
        }
    }

    /// Emit every pending step event in step order.
    pub(crate) fn flush(&self) {
        let events: Vec<SubagentStepEvent> = {
            let mut state = self.lock_state();
            state.pending.drain(..).collect()
        };
        for event in &events {
            self.output.emit_subagent_step(event);
        }
    }
}

/// Child-engine output sink for one background sub-agent.
///
/// Only `emit_tool_call` / `emit_tool_result` are observed (and stripped down
/// to tool name + lifecycle state). Text, thinking, stream, error, info and
/// nested sub-agent updates are dropped, keeping the existing silent
/// `NullSink` semantics for everything else.
pub(crate) struct SubagentStepSink {
    tracker: Arc<SubagentStepTracker>,
}

impl SubagentStepSink {
    pub(crate) fn new(tracker: Arc<SubagentStepTracker>) -> Self {
        Self { tracker }
    }
}

impl OutputSink for SubagentStepSink {
    fn emit_text_delta(&self, _text: &str, _msg_id: &str) {}

    fn emit_thinking(&self, _text: &str, _msg_id: &str) {}

    fn emit_tool_call(&self, tool_use_id: &str, name: &str, _input: &str) {
        self.tracker.on_tool_call(tool_use_id, name);
    }

    fn emit_tool_result(&self, tool_use_id: &str, _name: &str, is_error: bool, _content: &str) {
        self.tracker.on_tool_result(tool_use_id, is_error);
    }

    fn emit_stream_start(&self, _msg_id: &str) {}

    fn emit_stream_end(
        &self,
        _msg_id: &str,
        _turns: usize,
        _input_tokens: u64,
        _output_tokens: u64,
        _cache_creation_tokens: u64,
        _cache_read_tokens: u64,
    ) {
    }

    fn emit_error(&self, _msg: &str) {}

    fn emit_info(&self, _msg: &str) {}
}

#[cfg(test)]
#[path = "steps_test.rs"]
mod steps_test;
