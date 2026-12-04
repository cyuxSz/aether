//! Identificadores tipados sobre UUID v7.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Error al interpretar un identificador desde texto.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("identificador invalido: {0}")]
pub struct ErrorId(String);

macro_rules! definir_id {
    ($(#[$meta:meta])* $nombre:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $nombre(Uuid);

        impl $nombre {
            /// Genera un identificador nuevo (UUID v7, ordenable por tiempo).
            pub fn nuevo() -> Self {
                Self(Uuid::now_v7())
            }
        }

        impl fmt::Display for $nombre {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0.hyphenated(), f)
            }
        }

        impl FromStr for $nombre {
            type Err = ErrorId;

            fn from_str(texto: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(texto)
                    .map(Self)
                    .map_err(|e| ErrorId(e.to_string()))
            }
        }
    };
}

definir_id!(
    /// Identificador de un proyecto.
    ProyectoId
);
definir_id!(
    /// Identificador de un hilo.
    HiloId
);
definir_id!(
    /// Identificador de un turno.
    TurnoId
);
definir_id!(
    /// Identificador de un mensaje.
    MensajeId
);
definir_id!(
    /// Identificador de una aprobación.
    AprobacionId
);
