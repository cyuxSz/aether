//! Tipos de dominio: entidades, estados e instantes.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::ids::{AprobacionId, HiloId, MensajeId, ProyectoId, TurnoId};

/// Milisegundos UTC desde la época Unix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Instante(pub i64);

impl Instante {
    /// Instante actual según el reloj del sistema.
    pub fn ahora() -> Self {
        Self::desde_system_time(SystemTime::now())
    }

    /// Convierte un `SystemTime`; antes de la época Unix el resultado es negativo.
    pub fn desde_system_time(t: SystemTime) -> Self {
        let ms = match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_millis() as i64,
            Err(e) => -(e.duration().as_millis() as i64),
        };
        Self(ms)
    }
}

/// Estado de un hilo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EstadoHilo {
    Inactivo,
    Ocupado,
}

/// Estado de un turno.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EstadoTurno {
    Pendiente,
    Corriendo,
    EsperandoAprobacion,
    Completado,
    Fallido,
    Cancelado,
    /// Cerrado sin respuesta del agente (p. ej. tras un cierre inesperado de la app).
    Interrumpido,
}

impl EstadoTurno {
    /// Un turno terminal ya no cambia de estado.
    pub fn es_terminal(self) -> bool {
        matches!(
            self,
            Self::Completado | Self::Fallido | Self::Cancelado | Self::Interrumpido
        )
    }
}

/// Autor de un mensaje.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rol {
    Usuario,
    Asistente,
    Sistema,
    Herramienta,
}

/// Estado de una aprobación.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EstadoAprobacion {
    Pendiente,
    Aprobada,
    Rechazada,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proyecto {
    pub id: ProyectoId,
    pub nombre: String,
    pub ruta: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hilo {
    pub id: HiloId,
    pub proyecto: ProyectoId,
    pub titulo: String,
    pub proveedor: String,
    pub estado: EstadoHilo,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turno {
    pub id: TurnoId,
    pub hilo: HiloId,
    pub estado: EstadoTurno,
    pub inicio: Instante,
    pub fin: Option<Instante>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mensaje {
    pub id: MensajeId,
    pub hilo: HiloId,
    pub turno: Option<TurnoId>,
    pub rol: Rol,
    pub contenido: String,
    pub creado: Instante,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Aprobacion {
    pub id: AprobacionId,
    pub turno: TurnoId,
    pub descripcion: String,
    pub estado: EstadoAprobacion,
}

/// Worktree propio de un hilo: ruta en disco y rama que lo respalda.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeHilo {
    pub hilo: HiloId,
    pub ruta: String,
    pub rama: String,
}

/// Checkpoint del arbol de trabajo tomado antes de un turno.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointTurno {
    pub turno: TurnoId,
    pub hilo: HiloId,
    /// Numero del checkpoint dentro del hilo (el de la referencia).
    pub numero: u32,
    /// Referencia oculta que apunta al commit del checkpoint.
    pub referencia: String,
    /// Hash del commit del checkpoint.
    pub commit: String,
}

/// Porcentaje de uso de cuota a partir del cual se avisa al usuario.
pub const UMBRAL_AVISO_CUOTA_PCT: u8 = 80;

/// Última lectura conocida de la cuota de un proveedor de agentes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EstadoCuota {
    /// Nombre normalizado del proveedor (minúsculas, sin espacios externos).
    pub proveedor: String,
    /// Porcentaje usado de la ventana vigente (`0..=100`).
    #[serde(default)]
    pub usado_pct: Option<u8>,
    /// Ventana a la que se refiere el porcentaje (p. ej. `five_hour`).
    #[serde(default)]
    pub ventana: Option<String>,
    /// Instante en que la ventana se reinicia, si se conoce.
    #[serde(default)]
    pub reinicio: Option<Instante>,
    /// La cuota está agotada hasta `reinicio`.
    #[serde(default)]
    pub agotada: bool,
    /// Costo acumulado reportado por el proveedor, en dólares.
    #[serde(default)]
    pub costo_usd: Option<f64>,
    /// Instante de la última lectura.
    pub actualizado: Instante,
}

/// Convierte un enum de estado a su texto `snake_case` (el mismo que usa serde).
macro_rules! texto_de_enum {
    ($tipo:ident { $($variante:ident => $texto:literal),+ $(,)? }) => {
        impl $tipo {
            /// Texto estable usado en la base de datos.
            pub fn como_texto(self) -> &'static str {
                match self { $(Self::$variante => $texto),+ }
            }

            /// Inverso de `como_texto`.
            pub fn desde_texto(texto: &str) -> Option<Self> {
                match texto { $($texto => Some(Self::$variante),)+ _ => None }
            }
        }
    };
}

texto_de_enum!(EstadoHilo { Inactivo => "inactivo", Ocupado => "ocupado" });
texto_de_enum!(EstadoTurno {
    Pendiente => "pendiente",
    Corriendo => "corriendo",
    EsperandoAprobacion => "esperando_aprobacion",
    Completado => "completado",
    Fallido => "fallido",
    Cancelado => "cancelado",
    Interrumpido => "interrumpido",
});
texto_de_enum!(Rol {
    Usuario => "usuario",
    Asistente => "asistente",
    Sistema => "sistema",
    Herramienta => "herramienta",
});
texto_de_enum!(EstadoAprobacion {
    Pendiente => "pendiente",
    Aprobada => "aprobada",
    Rechazada => "rechazada",
});
