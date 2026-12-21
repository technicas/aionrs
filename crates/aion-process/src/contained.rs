use std::io::Result;
use std::process::ExitStatus;

use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use crate::containment::ChildContainment;

/// A spawned child process that is placed in a containment boundary (Windows
/// Job Object / Unix process group) so the whole process tree can be
/// terminated reliably.
///
/// The caller configures stdio/env/cwd on `Command` before calling
/// [`ContainedChild::spawn`]. Dropping the value terminates any still-running
/// process tree on a best-effort basis.
pub struct ContainedChild {
    child: Child,
    containment: ChildContainment,
    child_id: Option<u32>,
}

impl ContainedChild {
    /// Spawn `command` inside a containment boundary.
    pub fn spawn(command: &mut Command) -> Result<Self> {
        command.kill_on_drop(true);
        ChildContainment::configure(command);
        let mut child = command.spawn()?;
        let child_id = child.id();
        let containment = ChildContainment::attach(&mut child)?;
        Ok(Self {
            child,
            containment,
            child_id,
        })
    }

    /// OS process id of the direct child, when still available.
    pub fn id(&self) -> Option<u32> {
        self.child_id
    }

    /// Take the child's stdin pipe, when it was configured as piped.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    /// Take the child's stdout pipe, when it was configured as piped.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    /// Take the child's stderr pipe, when it was configured as piped.
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// Non-blocking exit check.
    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Terminate the whole process tree (Windows Job Object / Unix group).
    pub fn terminate(&mut self) -> Result<()> {
        self.containment.terminate(&mut self.child, self.child_id)
    }
}

impl Drop for ContainedChild {
    fn drop(&mut self) {
        let _terminate_result = self.containment.terminate(&mut self.child, self.child_id);
    }
}

#[cfg(test)]
#[path = "contained_test.rs"]
mod contained_test;
