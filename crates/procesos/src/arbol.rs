//! Control del árbol de procesos: Job Object (Windows) o grupo de procesos (Unix).

use tokio::process::{Child, Command};

#[cfg(windows)]
pub(crate) struct Arbol {
    job: Option<win32job::Job>,
}

#[cfg(windows)]
impl Arbol {
    pub(crate) fn preparar(_cmd: &mut Command) {}

    pub(crate) fn asignar(hijo: &Child) -> Self {
        let job = (|| {
            let job = win32job::Job::create_with_limit_info(
                win32job::ExtendedLimitInfo::new().limit_kill_on_job_close(),
            )
            .ok()?;
            let handle = hijo.raw_handle()?;
            job.assign_process(handle as isize).ok()?;
            Some(job)
        })();
        Self { job }
    }

    /// Soltar el Job cierra su handle y el SO mata todo el árbol.
    pub(crate) fn matar(&mut self) {
        self.job = None;
    }
}

#[cfg(unix)]
pub(crate) struct Arbol {
    pgid: Option<i32>,
}

#[cfg(unix)]
impl Arbol {
    pub(crate) fn preparar(cmd: &mut Command) {
        cmd.process_group(0);
    }

    pub(crate) fn asignar(hijo: &Child) -> Self {
        Self {
            pgid: hijo.id().and_then(|p| i32::try_from(p).ok()),
        }
    }

    pub(crate) fn matar(&mut self) {
        if let Some(pgid) = self.pgid.take() {
            // El grupo ya puede no existir; el error no importa.
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(pgid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}
