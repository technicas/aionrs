use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aion_protocol::events::StepStatus;

use super::*;
use crate::output::{OutputSink, SubagentStepEvent};

#[derive(Default)]
struct CaptureSink {
    steps: Mutex<Vec<SubagentStepEvent>>,
}

impl CaptureSink {
    fn steps(&self) -> Vec<SubagentStepEvent> {
        self.steps.lock().unwrap().clone()
    }
}

impl OutputSink for CaptureSink {
    fn emit_text_delta(&self, _: &str, _: &str) {}
    fn emit_thinking(&self, _: &str, _: &str) {}
    fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
    fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
    fn emit_stream_start(&self, _: &str) {}
    fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
    fn emit_error(&self, _: &str) {}
    fn emit_info(&self, _: &str) {}
    fn emit_subagent_step(&self, event: &SubagentStepEvent) {
        self.steps.lock().unwrap().push(event.clone());
    }
}

fn tracker_with(id: &str, capture: Arc<CaptureSink>, run_seq: u64) -> (Arc<SubagentStepTracker>, Arc<AtomicU64>) {
    let run_seq = Arc::new(AtomicU64::new(run_seq));
    let tracker = Arc::new(SubagentStepTracker::new(
        id.to_string(),
        capture,
        Arc::clone(&run_seq),
        Duration::from_millis(250),
    ));
    (tracker, run_seq)
}

#[test]
fn step_sink_forwards_only_tool_lifecycle_and_redacts_payloads() {
    let capture = Arc::new(CaptureSink::default());
    let (tracker, _run_seq) = tracker_with("sa_test", Arc::clone(&capture), 2);
    let sink = SubagentStepSink::new(Arc::clone(&tracker));

    sink.emit_text_delta("secret assistant text", "msg-1");
    sink.emit_thinking("secret thinking", "msg-1");
    sink.emit_stream_start("msg-1");
    sink.emit_error("secret error");
    sink.emit_info("secret info");
    sink.emit_tool_call("call_1", "Read", r#"{"file_path":"/secret/path.txt"}"#);
    sink.emit_tool_result("call_1", "Read", false, "SECRET FILE CONTENT");
    tracker.flush();

    let events = capture.steps();
    assert_eq!(events.len(), 1, "only one coalesced tool lifecycle event expected");
    let event = &events[0];
    assert_eq!(event.subagent_id, "sa_test");
    assert_eq!(event.run_seq, 2);
    assert_eq!(event.step_index, 1);
    assert_eq!(event.call_id, "call_1");
    assert_eq!(event.tool_name, "Read");
    assert_eq!(event.status, StepStatus::Done);
    assert!(event.elapsed_ms.is_some(), "completed step carries elapsed time");

    let debug = format!("{event:?}");
    for forbidden in [
        "secret",
        "/secret/path.txt",
        "SECRET FILE CONTENT",
        "file_path",
        "assistant text",
        "thinking",
    ] {
        assert!(
            !debug.contains(forbidden),
            "step event must not carry payload {forbidden}: {debug}"
        );
    }
}

#[test]
fn tracker_coalesces_running_and_done_within_batch() {
    let capture = Arc::new(CaptureSink::default());
    let (tracker, _run_seq) = tracker_with("sa_coalesce", Arc::clone(&capture), 1);
    let sink = SubagentStepSink::new(Arc::clone(&tracker));

    sink.emit_tool_call("fast", "Glob", "input");
    sink.emit_tool_result("fast", "Glob", false, "output");
    assert!(
        capture.steps().is_empty(),
        "events must stay batched until the flush interval or terminal flush"
    );

    tracker.flush();
    let events = capture.steps();
    assert_eq!(events.len(), 1, "running+done collapse to the latest state");
    assert_eq!(events[0].step_index, 1);
    assert_eq!(events[0].status, StepStatus::Done);
    assert!(events[0].elapsed_ms.is_some());

    sink.emit_tool_call("slow", "ExecCommand", "input");
    tracker.flush();
    let events = capture.steps();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].step_index, 2);
    assert_eq!(events[1].status, StepStatus::Running);
    assert_eq!(events[1].elapsed_ms, None);

    sink.emit_tool_result("slow", "ExecCommand", true, "error output");
    tracker.flush();
    let events = capture.steps();
    assert_eq!(events.len(), 3);
    assert_eq!(events[2].step_index, 2);
    assert_eq!(events[2].status, StepStatus::Error);
    assert!(events[2].elapsed_ms.is_some());
}

#[test]
fn tracker_batches_multiple_steps_in_order() {
    let capture = Arc::new(CaptureSink::default());
    let (tracker, _run_seq) = tracker_with("sa_batch", Arc::clone(&capture), 1);
    let sink = SubagentStepSink::new(Arc::clone(&tracker));

    sink.emit_tool_call("c1", "Glob", "input");
    sink.emit_tool_result("c1", "Glob", false, "output");
    sink.emit_tool_call("c2", "Grep", "input");
    sink.emit_tool_result("c2", "Grep", true, "output");
    tracker.flush();

    let events = capture.steps();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].step_index, 1);
    assert_eq!(events[0].tool_name, "Glob");
    assert_eq!(events[0].status, StepStatus::Done);
    assert_eq!(events[1].step_index, 2);
    assert_eq!(events[1].tool_name, "Grep");
    assert_eq!(events[1].status, StepStatus::Error);
}

#[test]
fn tracker_caps_emitted_steps_at_30_and_counts_steps_total() {
    let capture = Arc::new(CaptureSink::default());
    let (tracker, _run_seq) = tracker_with("sa_cap", Arc::clone(&capture), 1);
    let sink = SubagentStepSink::new(Arc::clone(&tracker));

    for index in 1..=35 {
        let call_id = format!("call_{index}");
        sink.emit_tool_call(&call_id, "Glob", "secret input");
        sink.emit_tool_result(&call_id, "Glob", false, "secret output");
    }
    tracker.flush();

    let events = capture.steps();
    assert_eq!(events.len(), MAX_SUBAGENT_STEPS as usize, "emitted cap is 30 steps");
    let indexes: Vec<u32> = events.iter().map(|event| event.step_index).collect();
    assert_eq!(indexes, (1..=MAX_SUBAGENT_STEPS).collect::<Vec<_>>());
    assert_eq!(tracker.steps_total(), 35, "steps_total counts steps beyond the cap");

    sink.emit_tool_call("call_36", "Glob", "input");
    sink.emit_tool_result("call_36", "Glob", false, "output");
    tracker.flush();
    assert_eq!(
        capture.steps().len(),
        MAX_SUBAGENT_STEPS as usize,
        "steps past the cap emit no events"
    );
    assert_eq!(tracker.steps_total(), 36);
}

#[test]
fn tracker_captures_run_seq_at_call_time_and_ignores_unmatched_results() {
    let capture = Arc::new(CaptureSink::default());
    let (tracker, run_seq) = tracker_with("sa_seq", Arc::clone(&capture), 2);
    let sink = SubagentStepSink::new(Arc::clone(&tracker));

    sink.emit_tool_call("c1", "Glob", "input");
    tracker.flush();
    run_seq.store(3, Ordering::Release);
    sink.emit_tool_result("c1", "Glob", false, "output");
    sink.emit_tool_result("unknown", "Glob", false, "output");
    tracker.flush();

    let events = capture.steps();
    assert_eq!(events.len(), 2);
    assert!(
        events.iter().all(|event| event.run_seq == 2),
        "done event keeps the call-time run_seq: {events:?}"
    );
    assert_eq!(events[1].status, StepStatus::Done);
    assert_eq!(tracker.steps_total(), 1);
}

#[test]
fn two_trackers_isolate_subagents() {
    let capture_a = Arc::new(CaptureSink::default());
    let capture_b = Arc::new(CaptureSink::default());
    let (tracker_a, _seq_a) = tracker_with("sa_a", Arc::clone(&capture_a), 1);
    let (tracker_b, _seq_b) = tracker_with("sa_b", Arc::clone(&capture_b), 4);
    let sink_a = SubagentStepSink::new(tracker_a.clone());
    let sink_b = SubagentStepSink::new(tracker_b.clone());

    sink_a.emit_tool_call("a1", "Glob", "a input");
    sink_b.emit_tool_call("b1", "Read", "b input");
    sink_b.emit_tool_result("b1", "Read", false, "b output");
    tracker_a.flush();
    tracker_b.flush();

    let events_a = capture_a.steps();
    let events_b = capture_b.steps();
    assert_eq!(events_a.len(), 1);
    assert!(
        events_a
            .iter()
            .all(|event| event.subagent_id == "sa_a" && event.run_seq == 1)
    );
    assert_eq!(events_b.len(), 1);
    assert!(
        events_b
            .iter()
            .all(|event| event.subagent_id == "sa_b" && event.run_seq == 4 && event.status == StepStatus::Done)
    );
}
