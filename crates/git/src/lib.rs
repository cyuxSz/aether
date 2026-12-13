//! Operaciones git del harness por hilo: worktrees, diff, checkpoints en refs ocultas y
//! commit/push/PR, con el CLI `git`/`gh` del sistema.
//!
//! Aether no ejecuta los hooks del repositorio: toda invocación de git desactiva `.git/hooks`
//! y cualquier `core.hooksPath` configurado, y `commit`/`push` llevan además `--no-verify`.
//! Un hook plantado en el repo (por ejemplo, por un agente) no corre sin aprobación.
//!
//! Requiere git >= 2.36 (`git worktree list --porcelain -z`).

mod checkpoint;
mod comando;
mod diff;
mod error;
mod estado;
mod publicar;
mod validar;
mod worktree;

pub use checkpoint::Checkpoint;
pub use diff::{ArchivoDiff, EstadoArchivo, Hunk, LineaDiff, parsear_diff};
pub use error::GitError;
pub use estado::{EntradaEstado, argumentos_estado, parsear_estado};
pub use publicar::{OpcionesPr, argumentos_pr};
pub use validar::{validar_hilo, validar_rama};
pub use worktree::{Repo, Worktree};
