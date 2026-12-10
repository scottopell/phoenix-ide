//! Shell subprocesses that run in their own process group, so a timeout can
//! end the shell together with every process it started.

/// Start the command as the leader of a new process group.
pub(crate) fn isolate(command: &mut tokio::process::Command) {
    command.process_group(0);
}

/// Kill the unreaped child's whole process group now.
pub(crate) fn kill_group(child: &tokio::process::Child) {
    drop(GroupKillOnDrop::new(child));
}

/// Kills the child's whole process group when dropped, unless disarmed after
/// the child was reaped. While the leader is unreaped its group ID cannot be
/// reused, so the kill can only reach processes this child started.
pub(crate) struct GroupKillOnDrop {
    group: Option<i32>,
}

impl GroupKillOnDrop {
    pub(crate) fn new(child: &tokio::process::Child) -> Self {
        Self {
            group: child.id().and_then(|id| i32::try_from(id).ok()),
        }
    }

    /// Call once `wait()` has reaped the child.
    pub(crate) fn disarm(&mut self) {
        self.group = None;
    }
}

impl Drop for GroupKillOnDrop {
    fn drop(&mut self) {
        if let Some(group) = self.group {
            // SAFETY: kill(2) has no memory-safety preconditions.
            let result = unsafe { libc::kill(-group, libc::SIGKILL) };
            if result != 0 {
                tracing::debug!(
                    error = %std::io::Error::last_os_error(),
                    "failed to kill subprocess group"
                );
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    /// Whether `pid` is gone (or a zombie) within two seconds.
    #[cfg(target_os = "linux")]
    pub(crate) async fn exits_soon(pid: &str) -> bool {
        for _ in 0..40 {
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(_) => return true,
                Ok(stat)
                    if stat
                        .rsplit(')')
                        .next()
                        .is_some_and(|rest| rest.trim_start().starts_with('Z')) =>
                {
                    return true;
                }
                // test-timing-allow: bounded polling for the kernel to report the exit
                Ok(_) => phoenix_time::timer::sleep(std::time::Duration::from_millis(50)).await,
            }
        }
        false
    }
}
