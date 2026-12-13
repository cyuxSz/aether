//! Runner de procesos para CLIs de agentes: stdio en pipe, NDJSON por stdout,
//! stderr acotado y cancelación con kill del árbol de procesos
//! (Job Object en Windows, grupo de procesos en Unix).

mod anillo;
mod arbol;
mod despierto;
mod proceso;
mod recursos;
mod spec;

pub use despierto::{Activador, ActivadorSistema, Despierto, TurnoDespierto};
pub use proceso::{Linea, MemoriaProceso, Proceso, Terminacion, lanzar};
pub use recursos::{
    AvisoRecursos, FuenteRecursos, Lecturas, NivelRecursos, Recurso, Sistema, Umbrales,
    consultar_recursos, evaluar, leer_recursos, parsear_loadavg, parsear_meminfo,
};
pub use spec::{
    CAPACIDAD_LINEAS_DEFECTO, CAPACIDAD_STDERR_DEFECTO, MAX_BYTES_EN_VUELO_DEFECTO,
    MAX_BYTES_LINEA_DEFECTO, Spec,
};
