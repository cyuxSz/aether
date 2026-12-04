use thiserror::Error;

/// Errores de las operaciones git.
#[derive(Debug, Error)]
pub enum GitError {
    /// Validación previa fallida; git no se ejecutó.
    #[error("argumento inválido: {0}")]
    ArgumentoInvalido(String),
    /// El comando terminó sin éxito; incluye su stderr.
    #[error("`{comando}` falló (código {codigo:?}): {stderr}")]
    Comando {
        comando: String,
        codigo: Option<i32>,
        stderr: String,
    },
    #[error("error de E/S: {0}")]
    Io(#[from] std::io::Error),
    /// Salida de git que no se pudo interpretar.
    #[error("salida de git no interpretable: {0}")]
    Salida(String),
    /// La restauración falló a medias; el estado previo está en el checkpoint de seguridad.
    #[error("restauración fallida ({causa}); el estado previo está en {referencia}")]
    RestauracionFallida {
        referencia: String,
        #[source]
        causa: Box<GitError>,
    },
}
