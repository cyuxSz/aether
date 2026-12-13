//! Adaptador ACP (Agent Client Protocol) sobre stdio JSON-RPC 2.0.
//!
//! Lanza por defecto `opencode acp` o `agy acp`; `ConfigAcp.programa` permite
//! sustituir el ejecutable y `ConfigAcp.env` reenvía al proceso los valores
//! que entregue explícitamente el llamador. El adaptador no gestiona la
//! autenticación: pertenece al propio agente.

pub mod protocolo;
pub mod sesion;

use serde_json::Value;

use crate::Capacidades;

pub use protocolo::{
    ActualizacionHerramienta, ActualizacionSesion, ActualizacionUso, BloqueContenido,
    CODIGO_ERROR_TRANSPORTE, CODIGO_METODO_NO_ENCONTRADO, CapacidadesAgente, ComandoDisponible,
    CostoAcp, DecisionPermiso, DetalleActualizacion, ErrorRpc, EventoAcp, IdRpc, InfoAgente,
    InfoInicializacion, InfoSesion, InfoSesionNueva, LlamadaHerramienta, MAX_BYTES_PROMPT,
    MAX_OPCIONES_PERMISO, MENSAJE_TRANSPORTE_RED, MENSAJE_TRANSPORTE_TIEMPO_AGOTADO, MensajeRpc,
    MetodoAuth, ModeloSesion, ModelosSesion, ModoSesion, ModosSesion, OpcionConfig, OpcionPermiso,
    PROMPT_CONTINUACION, RazonParada, ResultadoTurno, SolicitudPermiso, TipoErrorTransporte,
    TipoOpcionPermiso, UbicacionHerramienta, UsoTokensAcp, VERSION_PROTOCOLO, ValorOpcionConfig,
    clasificar_error_transporte, codificar_cancelacion, codificar_error_metodo_no_encontrado,
    codificar_inicializacion, codificar_nueva_sesion, codificar_prompt,
    codificar_respuesta_permiso, decodificar_respuesta_inicializacion,
    decodificar_respuesta_nueva_sesion, decodificar_respuesta_prompt, decodificar_str,
    decodificar_valor, sanear_urls,
};
pub use sesion::{
    AgenteAcp, ConfigAcp, MAX_APROBACIONES_PENDIENTES, MAX_BYTES_ENTRADA_APROBACION,
    MAX_BYTES_HANDSHAKE, MAX_COLA_SEGUIMIENTO, MAX_EVENTOS_HANDSHAKE, MAX_PETICIONES_PENDIENTES,
    PLAZO_HANDSHAKE_POR_DEFECTO, SesionAcp, construir_spec,
};

/// Errores del adaptador ACP.
#[derive(Debug, thiserror::Error)]
pub enum ErrorAcp {
    #[error("error de E/S con el proceso: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON inválido en el protocolo: {0}")]
    Json(#[from] serde_json::Error),
    #[error("mensaje de protocolo inválido: {0}")]
    Protocolo(String),
    #[error("error JSON-RPC en {metodo} ({codigo}): {mensaje}")]
    ErrorRpc {
        metodo: String,
        codigo: i64,
        mensaje: String,
        datos: Option<Box<Value>>,
    },
    #[error("el agente no respondió a {metodo} dentro del plazo")]
    PlazoAgotado { metodo: String },
    #[error("configuración inválida: {0}")]
    ConfiguracionInvalida(String),
    #[error("entrada inválida: {0}")]
    EntradaInvalida(String),
    #[error("capacidad no soportada: {0}")]
    CapacidadNoSoportada(&'static str),
    #[error("solicitud de aprobación desconocida o ya respondida: {0}")]
    AprobacionDesconocida(String),
    #[error("opción de permiso no ofrecida en la solicitud: {0}")]
    OpcionPermisoInvalida(String),
    #[error("no hay un turno activo")]
    SinTurnoActivo,
    #[error("la sesión ya terminó")]
    SesionTerminada,
    #[error("cola de seguimiento llena (máximo {maximo})")]
    ColaLlena { maximo: usize },
    #[error("demasiadas aprobaciones pendientes (máximo {maximo})")]
    DemasiadasAprobaciones { maximo: usize },
}

/// Capacidades declaradas por el adaptador ACP.
pub fn capacidades() -> Capacidades {
    Capacidades {
        aprobaciones: true,
        streaming_parcial: true,
        interrupcion_turno: true,
        steering: false,
        follow_up: true,
        reanudar_sesion: false,
    }
}
