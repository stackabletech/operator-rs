/// This is a bash snippet, which adds two functions out of interest:
///
/// 1. `prepare_signal_handlers` call this first to set up the needed traps
/// 2. `wait_for_termination` waits for the PID you passed as the first argument to terminate and
///    returns its exit status
///
/// A SIGTERM which arrives after `prepare_signal_handlers` but before `wait_for_termination` is
/// called exits the script with status `143`. A product already started in that window is killed
/// with the container instead of shut down gracefully.
///
/// A SIGTERM which arrives before `prepare_signal_handlers` does not stop the command that is
/// running. Kubernetes sends SIGTERM to the container's first process when the Pod is deleted.
/// That process is Bash, and how it reacts depends on the script's traps:
///
/// - If the script has _no_ trap at all, the kernel drops the signal. It delivers SIGTERM to the
///   first process of a container _only_ when that process has a handler for it. So the script
///   (`bash -c '…'`) continues until the termination grace period expires and Kubernetes sends a
///   SIGKILL, which can't be ignored.
/// - With an EXIT trap, Bash handles SIGTERM itself, so that it can run the EXIT trap. It does so
///   immediately when a SIGTERM arrives: it runs the EXIT trap, exits with status `143`, and the
///   running command dies with the container.
/// - But when the script itself sets a TERM trap, Bash runs that trap only after the command
///   running in the foreground has finished. The script then carries on.
///
/// [`manage_vector_shutdown_file_command`](crate::product_logging::framework::manage_vector_shutdown_file_command)
/// and [`capture_shell_output`](crate::product_logging::framework::capture_shell_output) set an
/// EXIT trap, so they also set an _explicit_ TERM trap, unless the script already has one, which
/// only records the signal. The running command, such as a NameNode format or a database
/// migration, finishes. `prepare_signal_handlers` then sees the recorded signal and exits with
/// status `143` instead of starting the product, and the EXIT trap still runs on that exit.
///
/// Until `prepare_signal_handlers`, that TERM trap makes a running `wait` builtin return early,
/// with status `143`, when the SIGTERM arrives.
///
/// An example use could be
/// ```text
/// {COMMON_BASH_TRAP_FUNCTIONS}
/// echo "Run before startup"
/// prepare_signal_handlers
/// {hadoop_home}/bin/hdfs {role} &
/// product_exit_code=0
/// wait_for_termination $! || product_exit_code=$?
/// echo "Run after termination"
/// exit "${product_exit_code}"
/// ```
// A `wait` status above 128 can mean two things:
// 1. bash reports a signal death as `128 + signal`
// 2. an in-progress `wait` aborts with such a status when a trapped signal arrives
//
// In case 2 the child is still running, so we wait again as long as it exists. The TERM trap
// stays installed until the child is gone: a further SIGTERM is forwarded to the child instead of
// terminating the script while the child shuts down. Resetting the trap does not help here,
// because a script with an `EXIT` trap still handles SIGTERM, even as PID 1.
//
// Once the child is gone, we wait a final time to get its actual status, which immediately
// returns the status again in case 1. This also covers a child which terminated before the
// `kill -0` check, while its status was not reported yet.
//
// In POSIX mode bash forgets the status of a child once `wait` reported it, so the final `wait`
// returns `127` in case 1. We then keep the status of the previous `wait`.
//
// See https://www.gnu.org/software/bash/manual/html_node/Signals.html
//
// A SIGTERM before the child PID is known exits the script instead of being forwarded once the
// child is started: bash 5.1 (UBI 9) regularly loses a SIGTERM sent to a child right after it
// was forked, and the child then runs until the termination grace period expires.
pub const COMMON_BASH_TRAP_FUNCTIONS: &str = r#"
prepare_signal_handlers()
{
    unset term_child_pid
    trap 'handle_term_signal' TERM
    if [[ -v stackable_sigterm_received ]]; then
        exit 143
    fi
}

handle_term_signal()
{
    if [ -n "${term_child_pid:-}" ]; then
        kill -TERM "${term_child_pid}" 2>/dev/null
    else
        exit 143
    fi
}

wait_for_termination()
{
    set +e
    term_child_pid=$1
    wait ${term_child_pid} 2>/dev/null
    term_child_status=$?
    while [ "${term_child_status}" -gt 128 ] && kill -0 "${term_child_pid}" 2>/dev/null; do
        wait ${term_child_pid} 2>/dev/null
        term_child_status=$?
    done
    trap - TERM
    if [ "${term_child_status}" -gt 128 ]; then
        wait ${term_child_pid} 2>/dev/null
        term_child_final_status=$?
        if [ "${term_child_final_status}" -ne 127 ]; then
            term_child_status=${term_child_final_status}
        fi
    fi
    set -e
    return ${term_child_status}
}
"#;

/// Runs the given script with the shell options of a product container and returns its exit
/// status and stdout.
#[cfg(test)]
pub(crate) fn run_container_script(script: &str) -> (i32, String) {
    let output = std::process::Command::new("bash")
        .args(["-euo", "pipefail", "-c", script])
        .output()
        .expect("bash should be executable in the test environment");
    let exit_code = output
        .status
        .code()
        .expect("the script should terminate regularly and not by a signal");
    let stdout = String::from_utf8(output.stdout).expect("the script should only print UTF-8");

    (exit_code, stdout)
}

#[cfg(test)]
mod tests {
    use indoc::formatdoc;

    use super::*;

    #[test]
    fn crash_with_command_after_the_call() {
        let (exit_code, stdout) = run_container_script(&formatdoc! {"
            {COMMON_BASH_TRAP_FUNCTIONS}
            prepare_signal_handlers
            bash -c 'exit 42' &
            product_exit_code=0
            wait_for_termination $! || product_exit_code=$?
            echo tail-ran
            exit \"${{product_exit_code}}\""
        });

        assert_eq!(42, exit_code);
        assert!(stdout.contains("tail-ran\n"));
    }

    #[test]
    fn second_sigterm_while_child_shuts_down() {
        let (exit_code, stdout) = run_container_script(&formatdoc! {"
            {COMMON_BASH_TRAP_FUNCTIONS}
            trap 'echo exit-trap-ran' EXIT
            prepare_signal_handlers
            (sleep 0.5; kill -TERM $$; sleep 0.3; kill -TERM $$) &
            bash -c 'trap \"sleep 1; echo child-stopped; exit 0\" TERM; sleep 10 >/dev/null 2>&1 & wait' &
            product_exit_code=0
            wait_for_termination $! || product_exit_code=$?
            echo tail-ran
            exit \"${{product_exit_code}}\""
        });

        assert_eq!(0, exit_code);
        assert!(stdout.contains("child-stopped\n"));
        assert!(stdout.contains("tail-ran\n"));
        assert!(stdout.contains("exit-trap-ran\n"));
    }

    #[test]
    fn exit_status_above_128_in_posix_mode() {
        let (exit_code, stdout) = run_container_script(&formatdoc! {"
            set -o posix
            {COMMON_BASH_TRAP_FUNCTIONS}
            prepare_signal_handlers
            bash -c 'exit 137' &
            product_exit_code=0
            wait_for_termination $! || product_exit_code=$?
            echo tail-ran
            exit \"${{product_exit_code}}\""
        });

        assert_eq!(137, exit_code);
        assert!(stdout.contains("tail-ran\n"));
    }

    /// A SIGTERM received before `prepare_signal_handlers` stops the script there with 143, so the
    /// product does not start on a Pod that is being deleted.
    #[test]
    fn recorded_sigterm_keeps_the_product_from_starting() {
        let (exit_code, stdout) = run_container_script(&formatdoc! {"
            {COMMON_BASH_TRAP_FUNCTIONS}
            # What the note-only TERM trap of the logging helpers sets when a SIGTERM arrives
            stackable_sigterm_received=1
            prepare_signal_handlers
            echo product-started"
        });

        assert_eq!(143, exit_code);
        assert!(!stdout.contains("product-started"));
    }

    #[test]
    fn sigterm_before_child_pid_is_known() {
        let (exit_code, stdout) = run_container_script(&formatdoc! {"
            {COMMON_BASH_TRAP_FUNCTIONS}
            prepare_signal_handlers
            kill -TERM $$
            echo child-started
            sleep 10 &
            wait_for_termination $!"
        });

        assert_eq!(143, exit_code);
        assert!(!stdout.contains("child-started"));
    }
}
