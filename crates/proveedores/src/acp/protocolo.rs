//! Tipos y codificación/decodificación JSON-RPC 2.0 del protocolo ACP sobre stdio.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::ErrorAcp;

/// Versión del protocolo ACP negociada en `initialize`.
pub const VERSION_PROTOCOLO: u64 = 1;

/// Código JSON-RPC 2.0 para método no encontrado (`Method not found`).
pub const CODIGO_METODO_NO_ENCONTRADO: i64 = -32601;

/// Tamaño máximo en bytes de un prompt de texto enviado por `session/prompt`.
pub const MAX_BYTES_PROMPT: usize = 1024 * 1024;

/// Cantidad máxima de opciones permitidas en una solicitud `session/request_permission`.
pub const MAX_OPCIONES_PERMISO: usize = 32;

/// Identificador JSON-RPC 2.0 (entero o cadena).
///
/// Preserva el tipo exacto al correlacionar o responder peticiones del agente.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum IdRpc {
    Numero(i64),
    Texto(String),
}

impl IdRpc {
    /// Convierte el identificador a su representación `serde_json::Value` exacta.
    pub fn a_valor(&self) -> Value {
        match self {
            Self::Numero(n) => Value::from(*n),
            Self::Texto(s) => Value::String(s.clone()),
        }
    }
}

impl fmt::Display for IdRpc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Numero(n) => write!(f, "{n}"),
            Self::Texto(s) => f.write_str(s),
        }
    }
}

/// Objeto `error` de una respuesta JSON-RPC 2.0.
///
/// Seguridad: `mensaje` y `datos` provienen del subproceso y son datos no
/// confiables; deben escaparse antes de mostrarse al usuario.
#[derive(Clone, Debug, PartialEq)]
pub struct ErrorRpc {
    pub codigo: i64,
    pub mensaje: String,
    pub datos: Option<Value>,
}

impl ErrorRpc {
    /// Tipo de error de transporte si este error lo generó la sesión al
    /// detectar un corte de red del agente (`CODIGO_ERROR_TRANSPORTE` y
    /// `datos.categoria == "transporte"`); `None` en cualquier otro caso.
    pub fn tipo_transporte(&self) -> Option<TipoErrorTransporte> {
        if self.codigo != CODIGO_ERROR_TRANSPORTE {
            return None;
        }
        let datos = self.datos.as_ref()?.as_object()?;
        if datos.get("categoria").and_then(Value::as_str) != Some("transporte") {
            return None;
        }
        match datos.get("tipo").and_then(Value::as_str)? {
            "red" => Some(TipoErrorTransporte::Red),
            "tiempo_agotado" => Some(TipoErrorTransporte::TiempoAgotado),
            _ => None,
        }
    }
}

/// Código JSON-RPC con el que la sesión informa un turno fallido por un error
/// de transporte del agente (corte de red sin estado HTTP).
pub const CODIGO_ERROR_TRANSPORTE: i64 = -32098;

/// Prompt que se envía una sola vez para continuar un turno cortado por la red
/// cuando el modelo ya había respondido algo.
pub const PROMPT_CONTINUACION: &str = "continue";

/// Mensaje para el usuario ante un corte de red del agente.
pub const MENSAJE_TRANSPORTE_RED: &str =
    "Antigravity perdió la conexión con el servidor. Reintenta el turno.";

/// Mensaje para el usuario cuando el agente agotó la espera del servidor.
pub const MENSAJE_TRANSPORTE_TIEMPO_AGOTADO: &str =
    "Antigravity agotó el tiempo de espera del servidor. Reintenta el turno.";

/// Tamaño máximo del texto analizado por `clasificar_error_transporte` (16 KiB).
const MAX_BYTES_ERROR_TRANSPORTE: usize = 16 * 1024;

/// Prefijos con los que debe empezar un fragmento para considerarse error de transporte.
const PREFIJOS_ERROR_TRANSPORTE: &[&str] = &[
    "There was a network issue connecting to the server",
    "API error (attempt ",
    "agent executor error:",
    "stream reading error:",
    "request failed:",
];

/// Marcadores de corte de red (aparte de `EOF` como token independiente).
const MARCADORES_TRANSPORTE_RED: &[&str] = &[
    "unexpected EOF",
    "connection reset by peer",
    "broken pipe",
    "network is unreachable",
    "no such host",
    "TLS handshake timeout",
    "i/o timeout",
    "context deadline exceeded",
    "connection refused",
    "use of closed network connection",
];

/// Clase de error de transporte reportado por el agente sin estado HTTP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TipoErrorTransporte {
    /// Conexión cortada (`EOF`, conexión reiniciada, red inalcanzable...).
    Red,
    /// El flujo dejó de recibir datos (`stream idle timeout`).
    TiempoAgotado,
}

impl TipoErrorTransporte {
    /// Mensaje limpio, sin URLs ni detalles internos, para mostrar al usuario.
    pub fn mensaje(self) -> &'static str {
        match self {
            Self::Red => MENSAJE_TRANSPORTE_RED,
            Self::TiempoAgotado => MENSAJE_TRANSPORTE_TIEMPO_AGOTADO,
        }
    }

    /// Identificador estable usado en `ErrorRpc.datos.tipo`.
    pub(crate) fn clave(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::TiempoAgotado => "tiempo_agotado",
        }
    }
}

fn tiene_tres_digitos_ascii(bytes: &[u8]) -> bool {
    bytes.len() >= 3 && bytes[..3].iter().all(u8::is_ascii_digit)
}

/// Detecta si el texto incluye un código de estado HTTP o gRPC (`(code NNN)`,
/// `HTTP NNN` o `Error NNN, Message:`), que pertenece a otra clase de error.
fn contiene_estado_http_o_grpc(texto: &str) -> bool {
    let bytes = texto.as_bytes();
    for (i, _) in texto.match_indices("(code ") {
        let resto = &bytes[i + "(code ".len()..];
        if tiene_tres_digitos_ascii(resto) && resto.get(3) == Some(&b')') {
            return true;
        }
    }
    for (i, _) in texto.match_indices("HTTP ") {
        let resto = &bytes[i + "HTTP ".len()..];
        if tiene_tres_digitos_ascii(resto) && !resto.get(3).is_some_and(u8::is_ascii_digit) {
            return true;
        }
    }
    for (i, _) in texto.match_indices("Error ") {
        let resto = &bytes[i + "Error ".len()..];
        if tiene_tres_digitos_ascii(resto) && resto[3..].starts_with(b", Message:") {
            return true;
        }
    }
    false
}

fn es_caracter_palabra(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Indica si `EOF` aparece como token independiente (sin letras, dígitos ni `_` pegados).
fn contiene_token_eof(texto: &str) -> bool {
    for (inicio, _) in texto.match_indices("EOF") {
        let antes_ok = texto[..inicio]
            .chars()
            .next_back()
            .is_none_or(|c| !es_caracter_palabra(c));
        let despues_ok = texto[inicio + "EOF".len()..]
            .chars()
            .next()
            .is_none_or(|c| !es_caracter_palabra(c));
        if antes_ok && despues_ok {
            return true;
        }
    }
    false
}

/// Clasifica el texto de un fragmento del agente como error de transporte.
pub fn clasificar_error_transporte(texto: &str) -> Option<TipoErrorTransporte> {
    let recortado = texto.trim();
    if recortado.is_empty() || recortado.len() > MAX_BYTES_ERROR_TRANSPORTE {
        return None;
    }
    if !PREFIJOS_ERROR_TRANSPORTE
        .iter()
        .any(|prefijo| recortado.starts_with(prefijo))
    {
        return None;
    }
    if contiene_estado_http_o_grpc(recortado) {
        return None;
    }
    if recortado.contains("request failed: stream idle timeout") {
        return Some(TipoErrorTransporte::TiempoAgotado);
    }
    if recortado.contains("There was a network issue connecting to the server") {
        return Some(TipoErrorTransporte::Red);
    }
    let tiene_contexto_red =
        recortado.contains("stream reading error:") || recortado.contains("request failed: ");
    if tiene_contexto_red
        && (MARCADORES_TRANSPORTE_RED
            .iter()
            .any(|marcador| recortado.contains(marcador))
            || contiene_token_eof(recortado))
    {
        return Some(TipoErrorTransporte::Red);
    }
    None
}

fn longitud_esquema_url(resto: &str) -> Option<usize> {
    let bytes = resto.as_bytes();
    if bytes
        .get(..8)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"https://"))
    {
        Some(8)
    } else if bytes
        .get(..7)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"http://"))
    {
        Some(7)
    } else {
        None
    }
}

/// Sustituye cada URL `http(s)://` del texto por `[url]`.
pub fn sanear_urls(texto: &str) -> String {
    let mut salida = String::with_capacity(texto.len());
    let mut i = 0;
    while i < texto.len() {
        let resto = &texto[i..];
        if let Some(prefijo) = longitud_esquema_url(resto) {
            salida.push_str("[url]");
            let mut j = i + prefijo;
            while let Some(c) = texto[j..].chars().next() {
                if c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ',') {
                    break;
                }
                j += c.len_utf8();
            }
            i = j;
        } else if let Some(c) = resto.chars().next() {
            salida.push(c);
            i += c.len_utf8();
        } else {
            break;
        }
    }
    salida
}

/// Mensaje JSON-RPC 2.0 decodificado del cable antes de correlacionar respuestas.
#[derive(Clone, Debug, PartialEq)]
pub enum MensajeRpc {
    /// Respuesta exitosa (`result`) a una petición previa del cliente.
    RespuestaOk { id: IdRpc, resultado: Value },
    /// Respuesta de error (`error`) a una petición previa del cliente.
    RespuestaError { id: IdRpc, error: ErrorRpc },
    /// Solicitud interactiva de permiso del agente (`session/request_permission`).
    SolicitudPermiso(SolicitudPermiso),
    /// Petición del agente con un método no soportado por el cliente.
    PeticionNoSoportada {
        id: IdRpc,
        metodo: String,
        params: Value,
    },
    /// Notificación `session/update` conocida.
    ActualizacionSesion(ActualizacionSesion),
    /// Notificación o variante `sessionUpdate` no modelada; conserva el JSON original.
    Desconocido(Value),
}

/// Evento emitido por una sesión ACP activa.
///
/// Seguridad: todo texto contenido en los eventos proviene del subproceso y no
/// es confiable; debe escaparse antes de mostrarse al usuario.
#[derive(Clone, Debug, PartialEq)]
pub enum EventoAcp {
    /// Actualización incremental de la sesión (`session/update`).
    Actualizacion(ActualizacionSesion),
    /// Solicitud interactiva de permiso (`session/request_permission`).
    SolicitudPermiso(SolicitudPermiso),
    /// Solicitud de permiso que la sesión canceló automáticamente sin
    /// retenerla (fuera de turno, de otra sesión, carga enorme...). No admite respuesta.
    SolicitudPermisoRechazada {
        solicitud: SolicitudPermiso,
        motivo: String,
    },
    /// Petición del agente rechazada automáticamente con error JSON-RPC `-32601`.
    PeticionNoSoportada {
        id: IdRpc,
        metodo: String,
        params: Value,
    },
    /// Resultado final del turno (`session/prompt`).
    Resultado(ResultadoTurno),
    /// Error JSON-RPC recibido como respuesta al turno (`session/prompt`).
    ErrorTurno(ErrorRpc),
    /// Notificación o `sessionUpdate` no modelado; conserva el JSON crudo.
    Desconocido(Value),
    /// Línea recibida por stdout que no era JSON válido.
    LineaCruda(String),
}

/// Información negociada al completar `initialize`.
#[derive(Clone, Debug, PartialEq)]
pub struct InfoInicializacion {
    pub protocol_version: u64,
    pub agente: Option<InfoAgente>,
    pub capacidades_agente: CapacidadesAgente,
    pub metodos_auth: Vec<MetodoAuth>,
    pub meta: Option<Value>,
}

/// Identificación informativa reportada por el agente en `initialize.agentInfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoAgente {
    pub nombre: String,
    pub version: Option<String>,
}

/// Capacidades anunciadas por el agente en `initialize.agentCapabilities`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CapacidadesAgente {
    pub load_session: bool,
    pub prompt_imagen: bool,
    pub prompt_audio: bool,
    pub prompt_contexto_embebido: bool,
    pub puede_reanudar: bool,
    pub crudo: Value,
}

/// Método de autenticación informativo anunciado por el agente en `initialize`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetodoAuth {
    pub id: String,
    pub nombre: String,
    pub descripcion: Option<String>,
}

/// Información devuelta al crear una sesión con `session/new`.
#[derive(Clone, Debug, PartialEq)]
pub struct InfoSesionNueva {
    pub session_id: String,
    pub modos: Option<ModosSesion>,
    pub modelos: Option<ModelosSesion>,
    pub opciones_config: Vec<OpcionConfig>,
    pub meta: Option<Value>,
}

/// Modos de sesión anunciados por el agente en `session/new`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModosSesion {
    pub modo_actual: String,
    pub disponibles: Vec<ModoSesion>,
}

/// Modo individual dentro de `modes.availableModes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModoSesion {
    pub id: String,
    pub nombre: String,
    pub descripcion: Option<String>,
}

/// Modelos anunciados por el agente en `session/new`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelosSesion {
    pub modelo_actual: String,
    pub disponibles: Vec<ModeloSesion>,
}

/// Modelo individual dentro de `models.availableModels`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeloSesion {
    pub id: String,
    pub nombre: String,
    pub descripcion: Option<String>,
}

/// Opción de configuración anunciada en `session/new.configOptions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpcionConfig {
    pub id: String,
    pub nombre: String,
    pub descripcion: Option<String>,
    pub categoria: Option<String>,
    pub tipo: Option<String>,
    pub valor_actual: Option<String>,
    pub opciones: Vec<ValorOpcionConfig>,
}

/// Valor seleccionable dentro de una `OpcionConfig`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValorOpcionConfig {
    pub valor: String,
    pub nombre: String,
    pub descripcion: Option<String>,
}

/// Notificación `session/update` conocida.
///
/// Seguridad: el contenido de `detalle` proviene del subproceso y no es
/// confiable; la capa de presentación debe escaparlo antes de renderizarlo.
#[derive(Clone, Debug, PartialEq)]
pub struct ActualizacionSesion {
    pub session_id: String,
    pub detalle: DetalleActualizacion,
}

/// Variante concreta dentro de `session/update.params.update`.
#[derive(Clone, Debug, PartialEq)]
pub enum DetalleActualizacion {
    FragmentoMensaje {
        message_id: Option<String>,
        contenido: BloqueContenido,
    },
    FragmentoPensamiento {
        message_id: Option<String>,
        contenido: BloqueContenido,
    },
    LlamadaHerramienta(LlamadaHerramienta),
    ActualizacionHerramienta(ActualizacionHerramienta),
    Uso(ActualizacionUso),
    ComandosDisponibles(Vec<ComandoDisponible>),
    InfoSesion(InfoSesion),
}

/// Bloque de contenido dentro de un fragmento de mensaje o pensamiento.
#[derive(Clone, Debug, PartialEq)]
pub enum BloqueContenido {
    Texto { texto: String },
    Desconocido(Value),
}

/// Ruta y línea opcional asociadas a una llamada de herramienta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UbicacionHerramienta {
    pub ruta: String,
    pub linea: Option<u64>,
}

/// Llamada de herramienta (`tool_call` o `toolCall` en `session/request_permission`).
///
/// Seguridad: `titulo`, `ubicaciones`, `entrada_cruda` y `contenido` vienen
/// del subproceso y son datos no confiables.
#[derive(Clone, Debug, PartialEq)]
pub struct LlamadaHerramienta {
    pub tool_call_id: String,
    pub nombre: Option<String>,
    pub titulo: Option<String>,
    pub tipo: Option<String>,
    pub estado: Option<String>,
    pub ubicaciones: Vec<UbicacionHerramienta>,
    pub entrada_cruda: Option<Value>,
    pub contenido: Vec<Value>,
}

/// Actualización incremental de una llamada de herramienta (`tool_call_update`).
#[derive(Clone, Debug, PartialEq)]
pub struct ActualizacionHerramienta {
    pub tool_call_id: String,
    pub nombre: Option<String>,
    pub titulo: Option<String>,
    pub tipo: Option<String>,
    pub estado: Option<String>,
    pub ubicaciones: Vec<UbicacionHerramienta>,
    pub entrada_cruda: Option<Value>,
    pub salida_cruda: Option<Value>,
    pub contenido: Vec<Value>,
}

/// Actualización de consumo de contexto y costo (`usage_update`).
#[derive(Clone, Debug, PartialEq)]
pub struct ActualizacionUso {
    pub usados: Option<u64>,
    pub tamano: Option<u64>,
    pub costo: Option<CostoAcp>,
}

/// Costo reportado dentro de `usage_update`.
#[derive(Clone, Debug, PartialEq)]
pub struct CostoAcp {
    pub monto: f64,
    pub moneda: String,
}

/// Comando anunciado en `available_commands_update`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComandoDisponible {
    pub nombre: String,
    pub descripcion: Option<String>,
}

/// Metadatos actualizados de la sesión (`session_info_update`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoSesion {
    pub titulo: Option<String>,
    pub actualizado_en: Option<String>,
}

/// Solicitud interactiva de permiso (`session/request_permission`).
///
/// Seguridad: `llamada` y los textos de `opciones` vienen del subproceso y son
/// datos no confiables; deben escaparse antes de mostrarse al usuario.
#[derive(Clone, Debug, PartialEq)]
pub struct SolicitudPermiso {
    pub id: IdRpc,
    pub session_id: String,
    pub llamada: LlamadaHerramienta,
    pub opciones: Vec<OpcionPermiso>,
    /// Tamaño en bytes del `toolCall` serializado tal como lo envió el agente.
    pub bytes_llamada: usize,
}

/// Opción seleccionable dentro de `session/request_permission.params.options`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpcionPermiso {
    pub option_id: String,
    pub nombre: String,
    pub tipo: TipoOpcionPermiso,
}

/// Semántica declarada para una opción de permiso en ACP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TipoOpcionPermiso {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    Otro(String),
}

/// Decisión del host frente a una solicitud `session/request_permission`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecisionPermiso {
    /// Selecciona una de las opciones ofrecidas por el agente.
    Seleccionar { option_id: String },
    /// Cancela la solicitud sin ejecutar la acción.
    Cancelar,
}

/// Resultado final de un turno (`session/prompt`).
#[derive(Clone, Debug, PartialEq)]
pub struct ResultadoTurno {
    pub stop_reason: RazonParada,
    pub uso: Option<UsoTokensAcp>,
    pub meta: Option<Value>,
}

/// Razón de finalización de un turno ACP (`stopReason`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RazonParada {
    EndTurn,
    Cancelled,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Otro(String),
}

impl RazonParada {
    /// Indica si el turno terminó por cancelación.
    pub fn es_cancelado(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

/// Contadores de uso de tokens reportados en el resultado de `session/prompt`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsoTokensAcp {
    #[serde(default, alias = "inputTokens")]
    pub input_tokens: u64,
    #[serde(default, alias = "outputTokens")]
    pub output_tokens: u64,
    #[serde(default, alias = "totalTokens")]
    pub total_tokens: u64,
    #[serde(default, alias = "thoughtTokens")]
    pub thought_tokens: u64,
    #[serde(default, alias = "cachedReadTokens")]
    pub cached_read_tokens: u64,
    #[serde(default, alias = "cachedWriteTokens")]
    pub cached_write_tokens: u64,
}

/// Longitud máxima en bytes de los identificadores críticos.
const MAX_BYTES_IDENTIFICADOR: usize = 256;

fn protocolo(msg: impl Into<String>) -> ErrorAcp {
    ErrorAcp::Protocolo(msg.into())
}

fn entrada(msg: impl Into<String>) -> ErrorAcp {
    ErrorAcp::EntradaInvalida(msg.into())
}

/// Caracteres de control o de formato bidi/invisibles que no se admiten en identificadores:
/// incluye las etiquetas Unicode U+E0000..U+E007F y los selectores de variación
/// U+FE00..U+FE0F y U+E0100..U+E01EF.
fn es_caracter_prohibido(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{180E}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E007F}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{E0100}'..='\u{E01EF}'
        )
}

/// Sanea texto multilínea del agente (p. ej. su stderr): sin secuencias de terminal ni
/// caracteres de control o invisibles, salvo `\n` y `\t`.
pub(crate) fn texto_visible_multilinea(valor: &str) -> String {
    crate::saneo::texto_visible_multilinea(valor, es_caracter_prohibido)
}

/// Longitud máxima en bytes de las etiquetas que se muestran al usuario.
const MAX_BYTES_ETIQUETA: usize = 1024;

/// Longitud máxima en bytes de una ruta mostrada al usuario.
const MAX_BYTES_RUTA: usize = 4096;

/// Sanea una etiqueta del agente: sustituye caracteres de control o invisibles
/// por U+FFFD y la acota a `MAX_BYTES_ETIQUETA` bytes en límite de carácter.
fn texto_visible(valor: &str) -> String {
    texto_visible_acotado(valor, MAX_BYTES_ETIQUETA)
}

fn texto_visible_acotado(valor: &str, maximo: usize) -> String {
    let mut salida = String::with_capacity(valor.len().min(maximo));
    for c in valor.chars() {
        let c = if es_caracter_prohibido(c) {
            '\u{FFFD}'
        } else {
            c
        };
        if salida.len() + c.len_utf8() > maximo {
            break;
        }
        salida.push(c);
    }
    salida
}

fn problema_identificador(valor: &str) -> Option<&'static str> {
    if valor.trim().is_empty() {
        Some("vacío")
    } else if valor.len() > MAX_BYTES_IDENTIFICADOR {
        Some("demasiado largo")
    } else if valor.chars().any(es_caracter_prohibido) {
        Some("contiene caracteres de control o invisibles")
    } else {
        None
    }
}

/// Valida un identificador recibido del agente sin reflejar su valor en el error.
fn identificador_agente(campo: &str, valor: &str) -> Result<String, ErrorAcp> {
    match problema_identificador(valor) {
        Some(motivo) => Err(protocolo(format!("{campo} inválido: {motivo}"))),
        None => Ok(valor.to_owned()),
    }
}

/// Valida un identificador que Aether enviará al agente.
fn identificador_cliente(campo: &str, valor: &str) -> Result<(), ErrorAcp> {
    match problema_identificador(valor) {
        Some(motivo) => Err(entrada(format!("{campo} inválido: {motivo}"))),
        None => Ok(()),
    }
}

fn validar_id_cliente(id: &IdRpc) -> Result<(), ErrorAcp> {
    match id {
        IdRpc::Numero(_) => Ok(()),
        IdRpc::Texto(s) => identificador_cliente("id", s),
    }
}

pub(super) fn id_desde_valor(valor: &Value) -> Result<IdRpc, ErrorAcp> {
    match valor {
        Value::Number(n) => n
            .as_i64()
            .map(IdRpc::Numero)
            .ok_or_else(|| protocolo("id numérico fuera de rango")),
        Value::String(s) => Ok(IdRpc::Texto(identificador_agente("id", s)?)),
        _ => Err(protocolo("id inválido")),
    }
}

/// Texto de presentación del agente: sin caracteres de control y acotado.
fn etiqueta(obj: &Map<String, Value>, clave: &str) -> Option<String> {
    obj.get(clave).and_then(Value::as_str).map(texto_visible)
}

/// Identificador válido del agente; `None` si no cumple las reglas.
fn id_agente(valor: &str) -> Option<String> {
    identificador_agente("id", valor).ok()
}

fn texto_opcional(obj: &Map<String, Value>, clave: &str) -> Option<String> {
    obj.get(clave).and_then(Value::as_str).map(str::to_owned)
}

fn texto_requerido(obj: &Map<String, Value>, clave: &str) -> Result<String, ErrorAcp> {
    texto_opcional(obj, clave).ok_or_else(|| protocolo(format!("falta el campo {clave}")))
}

fn objeto<'a>(valor: &'a Value, contexto: &str) -> Result<&'a Map<String, Value>, ErrorAcp> {
    valor
        .as_object()
        .ok_or_else(|| protocolo(format!("{contexto} debe ser un objeto")))
}

fn no_nulo(obj: &Map<String, Value>, clave: &str) -> Option<Value> {
    obj.get(clave).filter(|v| !v.is_null()).cloned()
}

/// Decodifica una línea JSON-RPC 2.0 serializada en un `MensajeRpc`.
pub fn decodificar_str(linea: &str) -> Result<MensajeRpc, ErrorAcp> {
    let valor: Value = serde_json::from_str(linea)?;
    decodificar_valor(valor)
}

/// Decodifica un `serde_json::Value` JSON-RPC 2.0 en un `MensajeRpc`.
pub fn decodificar_valor(valor: Value) -> Result<MensajeRpc, ErrorAcp> {
    match clasificar(&valor)? {
        Some(mensaje) => Ok(mensaje),
        None => Ok(MensajeRpc::Desconocido(valor)),
    }
}

/// Clasifica un mensaje; `None` indica una notificación no modelada.
fn clasificar(valor: &Value) -> Result<Option<MensajeRpc>, ErrorAcp> {
    let obj = valor
        .as_object()
        .ok_or_else(|| protocolo("el mensaje debe ser un objeto JSON"))?;
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(protocolo("falta jsonrpc 2.0"));
    }
    let id = obj.get("id").map(id_desde_valor).transpose()?;

    let Some(metodo) = obj.get("method") else {
        let Some(id) = id else {
            return Err(protocolo("mensaje sin method ni id"));
        };
        return respuesta(obj, id).map(Some);
    };
    let metodo = metodo
        .as_str()
        .ok_or_else(|| protocolo("method debe ser una cadena"))?;
    identificador_agente("method", metodo)?;
    let params = obj.get("params").cloned().unwrap_or(Value::Null);

    match id {
        Some(id) if metodo == "session/request_permission" => {
            solicitud_permiso(id, &params).map(|s| Some(MensajeRpc::SolicitudPermiso(s)))
        }
        Some(id) => Ok(Some(MensajeRpc::PeticionNoSoportada {
            id,
            metodo: metodo.to_owned(),
            params,
        })),
        None if metodo == "session/update" => {
            Ok(actualizacion(&params)?.map(MensajeRpc::ActualizacionSesion))
        }
        None => Ok(None),
    }
}

fn respuesta(obj: &Map<String, Value>, id: IdRpc) -> Result<MensajeRpc, ErrorAcp> {
    match (obj.get("result"), obj.get("error")) {
        (Some(resultado), None) => Ok(MensajeRpc::RespuestaOk {
            id,
            resultado: resultado.clone(),
        }),
        (None, Some(error)) => {
            let error = objeto(error, "error")?;
            let codigo = error
                .get("code")
                .and_then(Value::as_i64)
                .ok_or_else(|| protocolo("error sin code entero"))?;
            let mensaje = error
                .get("message")
                .and_then(Value::as_str)
                .map(texto_visible)
                .ok_or_else(|| protocolo("error sin message de texto"))?;
            Ok(MensajeRpc::RespuestaError {
                id,
                error: ErrorRpc {
                    codigo,
                    mensaje,
                    datos: no_nulo(error, "data"),
                },
            })
        }
        (Some(_), Some(_)) => Err(protocolo("respuesta con result y error a la vez")),
        (None, None) => Err(protocolo("respuesta sin result ni error")),
    }
}

fn ubicaciones(obj: &Map<String, Value>) -> Vec<UbicacionHerramienta> {
    obj.get("locations")
        .and_then(Value::as_array)
        .map(|lista| {
            lista
                .iter()
                .filter_map(|u| {
                    let u = u.as_object()?;
                    Some(UbicacionHerramienta {
                        ruta: texto_visible_acotado(u.get("path")?.as_str()?, MAX_BYTES_RUTA),
                        linea: u.get("line").and_then(Value::as_u64),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn herramienta(obj: &Map<String, Value>) -> Result<ActualizacionHerramienta, ErrorAcp> {
    let tool_call_id = identificador_agente("toolCallId", &texto_requerido(obj, "toolCallId")?)?;
    let nombre = match texto_opcional(obj, "name") {
        Some(n) => Some(identificador_agente("name", &n)?),
        None => None,
    };
    Ok(ActualizacionHerramienta {
        tool_call_id,
        nombre,
        titulo: texto_opcional(obj, "title").map(|t| texto_visible(&t)),
        tipo: texto_opcional(obj, "kind").map(|t| texto_visible(&t)),
        estado: texto_opcional(obj, "status").map(|t| texto_visible(&t)),
        ubicaciones: ubicaciones(obj),
        entrada_cruda: no_nulo(obj, "rawInput"),
        salida_cruda: no_nulo(obj, "rawOutput"),
        contenido: obj
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    })
}

fn llamada_desde(h: ActualizacionHerramienta) -> LlamadaHerramienta {
    LlamadaHerramienta {
        tool_call_id: h.tool_call_id,
        nombre: h.nombre,
        titulo: h.titulo,
        tipo: h.tipo,
        estado: h.estado,
        ubicaciones: h.ubicaciones,
        entrada_cruda: h.entrada_cruda,
        contenido: h.contenido,
    }
}

fn bloque(obj: &Map<String, Value>) -> BloqueContenido {
    match obj.get("content") {
        Some(c) => match (c.get("type").and_then(Value::as_str), c.get("text")) {
            (Some("text"), Some(Value::String(t))) => BloqueContenido::Texto { texto: t.clone() },
            _ => BloqueContenido::Desconocido(c.clone()),
        },
        None => BloqueContenido::Desconocido(Value::Null),
    }
}

fn actualizacion(params: &Value) -> Result<Option<ActualizacionSesion>, ErrorAcp> {
    let params = objeto(params, "params de session/update")?;
    let session_id = identificador_agente("sessionId", &texto_requerido(params, "sessionId")?)?;
    let update = params
        .get("update")
        .ok_or_else(|| protocolo("session/update sin update"))?;
    let update = objeto(update, "update")?;
    let tipo = texto_requerido(update, "sessionUpdate")?;

    let detalle = match tipo.as_str() {
        "agent_message_chunk" => DetalleActualizacion::FragmentoMensaje {
            message_id: texto_opcional(update, "messageId"),
            contenido: bloque(update),
        },
        "agent_thought_chunk" => DetalleActualizacion::FragmentoPensamiento {
            message_id: texto_opcional(update, "messageId"),
            contenido: bloque(update),
        },
        "tool_call" => {
            DetalleActualizacion::LlamadaHerramienta(llamada_desde(herramienta(update)?))
        }
        "tool_call_update" => DetalleActualizacion::ActualizacionHerramienta(herramienta(update)?),
        "usage_update" => DetalleActualizacion::Uso(ActualizacionUso {
            usados: update.get("used").and_then(Value::as_u64),
            tamano: update.get("size").and_then(Value::as_u64),
            costo: update.get("cost").and_then(Value::as_object).and_then(|c| {
                Some(CostoAcp {
                    monto: c.get("amount")?.as_f64()?,
                    moneda: c.get("currency")?.as_str()?.to_owned(),
                })
            }),
        }),
        "available_commands_update" => DetalleActualizacion::ComandosDisponibles(
            update
                .get("availableCommands")
                .and_then(Value::as_array)
                .map(|lista| {
                    lista
                        .iter()
                        .filter_map(|c| {
                            let c = c.as_object()?;
                            Some(ComandoDisponible {
                                nombre: texto_visible(c.get("name")?.as_str()?),
                                descripcion: etiqueta(c, "description"),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
        ),
        "session_info_update" => DetalleActualizacion::InfoSesion(InfoSesion {
            titulo: texto_opcional(update, "title").map(|t| texto_visible(&t)),
            actualizado_en: texto_opcional(update, "updatedAt"),
        }),
        _ => return Ok(None),
    };
    Ok(Some(ActualizacionSesion {
        session_id,
        detalle,
    }))
}

fn tipo_opcion(kind: &str) -> TipoOpcionPermiso {
    match kind {
        "allow_once" => TipoOpcionPermiso::AllowOnce,
        "allow_always" => TipoOpcionPermiso::AllowAlways,
        "reject_once" => TipoOpcionPermiso::RejectOnce,
        "reject_always" => TipoOpcionPermiso::RejectAlways,
        otro => TipoOpcionPermiso::Otro(otro.to_owned()),
    }
}

fn solicitud_permiso(id: IdRpc, params: &Value) -> Result<SolicitudPermiso, ErrorAcp> {
    let params = objeto(params, "params de session/request_permission")?;
    let session_id = identificador_agente("sessionId", &texto_requerido(params, "sessionId")?)?;
    let llamada = params
        .get("toolCall")
        .ok_or_else(|| protocolo("session/request_permission sin toolCall"))?;
    let bytes_llamada = serde_json::to_vec(llamada)?.len();
    let llamada = llamada_desde(herramienta(objeto(llamada, "toolCall")?)?);

    let lista = params
        .get("options")
        .and_then(Value::as_array)
        .ok_or_else(|| protocolo("session/request_permission sin options"))?;
    if lista.is_empty() {
        return Err(protocolo("options vacío"));
    }
    if lista.len() > MAX_OPCIONES_PERMISO {
        return Err(protocolo("demasiadas opciones de permiso"));
    }
    let mut opciones: Vec<OpcionPermiso> = Vec::with_capacity(lista.len());
    for item in lista {
        let item = objeto(item, "opción de permiso")?;
        let option_id = identificador_agente("optionId", &texto_requerido(item, "optionId")?)?;
        if opciones.iter().any(|o| o.option_id == option_id) {
            return Err(protocolo("optionId duplicado"));
        }
        opciones.push(OpcionPermiso {
            option_id,
            nombre: texto_visible(&texto_requerido(item, "name")?),
            tipo: tipo_opcion(&texto_visible(&texto_requerido(item, "kind")?)),
        });
    }
    Ok(SolicitudPermiso {
        id,
        session_id,
        llamada,
        opciones,
        bytes_llamada,
    })
}

/// Decodifica el objeto `result` de la respuesta a `initialize`.
pub fn decodificar_respuesta_inicializacion(
    resultado: &Value,
) -> Result<InfoInicializacion, ErrorAcp> {
    let obj = objeto(resultado, "result de initialize")?;
    let protocol_version = obj
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| protocolo("initialize sin protocolVersion entero"))?;

    let agente = obj
        .get("agentInfo")
        .and_then(Value::as_object)
        .and_then(|a| {
            Some(InfoAgente {
                nombre: texto_visible(a.get("name")?.as_str()?),
                version: etiqueta(a, "version"),
            })
        });

    let capacidades_agente = match obj.get("agentCapabilities").and_then(Value::as_object) {
        Some(c) => {
            let prompt = c.get("promptCapabilities").and_then(Value::as_object);
            let marca = |m: Option<&Map<String, Value>>, clave: &str| {
                m.and_then(|m| m.get(clave))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            };
            CapacidadesAgente {
                load_session: marca(Some(c), "loadSession") || marca(Some(c), "load_session"),
                prompt_imagen: marca(prompt, "image"),
                prompt_audio: marca(prompt, "audio"),
                prompt_contexto_embebido: marca(prompt, "embeddedContext"),
                puede_reanudar: c
                    .get("sessionCapabilities")
                    .and_then(|s| s.get("resume"))
                    .is_some_and(|r| !r.is_null()),
                crudo: Value::Object(c.clone()),
            }
        }
        None => CapacidadesAgente::default(),
    };

    let metodos_auth = obj
        .get("authMethods")
        .and_then(Value::as_array)
        .map(|lista| {
            lista
                .iter()
                .filter_map(|m| {
                    let m = m.as_object()?;
                    Some(MetodoAuth {
                        id: id_agente(m.get("id")?.as_str()?)?,
                        nombre: etiqueta(m, "name").unwrap_or_default(),
                        descripcion: etiqueta(m, "description"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(InfoInicializacion {
        protocol_version,
        agente,
        capacidades_agente,
        metodos_auth,
        meta: no_nulo(obj, "_meta"),
    })
}

fn modos(valor: &Value) -> Option<ModosSesion> {
    let m = valor.as_object()?;
    Some(ModosSesion {
        modo_actual: id_agente(m.get("currentModeId")?.as_str()?)?,
        disponibles: m
            .get("availableModes")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .filter_map(|e| {
                        let e = e.as_object()?;
                        Some(ModoSesion {
                            id: id_agente(e.get("id")?.as_str()?)?,
                            nombre: etiqueta(e, "name").unwrap_or_default(),
                            descripcion: etiqueta(e, "description"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
    })
}

fn modelos(valor: &Value) -> Option<ModelosSesion> {
    let m = valor.as_object()?;
    Some(ModelosSesion {
        modelo_actual: id_agente(m.get("currentModelId")?.as_str()?)?,
        disponibles: m
            .get("availableModels")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .filter_map(|e| {
                        let e = e.as_object()?;
                        Some(ModeloSesion {
                            id: id_agente(e.get("modelId")?.as_str()?)?,
                            nombre: etiqueta(e, "name").unwrap_or_default(),
                            descripcion: etiqueta(e, "description"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
    })
}

fn opcion_config(valor: &Value) -> Option<OpcionConfig> {
    let o = valor.as_object()?;
    Some(OpcionConfig {
        id: id_agente(o.get("id")?.as_str()?)?,
        nombre: etiqueta(o, "name").unwrap_or_default(),
        descripcion: etiqueta(o, "description"),
        categoria: etiqueta(o, "category"),
        tipo: etiqueta(o, "type"),
        // Es un identificador: si no es válido se descarta en vez de alterarlo.
        valor_actual: o
            .get("currentValue")
            .and_then(Value::as_str)
            .and_then(id_agente),
        opciones: o
            .get("options")
            .and_then(Value::as_array)
            .map(|l| valores_config(l))
            .unwrap_or_default(),
    })
}

/// Decodifica los valores de un selector; los grupos (`options` anidadas sin
/// `value` propio) se aplanan conservando el orden.
fn valores_config(lista: &[Value]) -> Vec<ValorOpcionConfig> {
    let mut salida = Vec::new();
    for e in lista {
        let Some(e) = e.as_object() else { continue };
        if let Some(valor) = e.get("value").and_then(Value::as_str) {
            let Some(valor) = id_agente(valor) else {
                continue;
            };
            salida.push(ValorOpcionConfig {
                valor,
                nombre: etiqueta(e, "name").unwrap_or_default(),
                descripcion: etiqueta(e, "description"),
            });
        } else if let Some(grupo) = e.get("options").and_then(Value::as_array) {
            salida.extend(grupo.iter().filter_map(Value::as_object).filter_map(|g| {
                Some(ValorOpcionConfig {
                    valor: id_agente(g.get("value")?.as_str()?)?,
                    nombre: etiqueta(g, "name").unwrap_or_default(),
                    descripcion: etiqueta(g, "description"),
                })
            }));
        }
    }
    salida
}

/// Decodifica el objeto `result` de la respuesta a `session/new`.
pub fn decodificar_respuesta_nueva_sesion(resultado: &Value) -> Result<InfoSesionNueva, ErrorAcp> {
    let obj = objeto(resultado, "result de session/new")?;
    let session_id = identificador_agente("sessionId", &texto_requerido(obj, "sessionId")?)?;
    Ok(InfoSesionNueva {
        session_id,
        modos: obj.get("modes").and_then(modos),
        modelos: obj.get("models").and_then(modelos),
        opciones_config: obj
            .get("configOptions")
            .and_then(Value::as_array)
            .map(|l| l.iter().filter_map(opcion_config).collect())
            .unwrap_or_default(),
        meta: no_nulo(obj, "_meta"),
    })
}

/// Decodifica el objeto `result` de la respuesta a `session/prompt`.
pub fn decodificar_respuesta_prompt(resultado: &Value) -> Result<ResultadoTurno, ErrorAcp> {
    let obj = objeto(resultado, "result de session/prompt")?;
    let stop_reason = match texto_requerido(obj, "stopReason")?.as_str() {
        "end_turn" => RazonParada::EndTurn,
        "cancelled" => RazonParada::Cancelled,
        "max_tokens" => RazonParada::MaxTokens,
        "max_turn_requests" => RazonParada::MaxTurnRequests,
        "refusal" => RazonParada::Refusal,
        otro => RazonParada::Otro(otro.to_owned()),
    };
    let uso = obj
        .get("usage")
        .and_then(|u| serde_json::from_value::<UsoTokensAcp>(u.clone()).ok());
    Ok(ResultadoTurno {
        stop_reason,
        uso,
        meta: no_nulo(obj, "_meta"),
    })
}

/// Codifica la petición `initialize` anunciando `fs` y `terminal` en `false`.
pub fn codificar_inicializacion(id: &IdRpc) -> Result<Value, ErrorAcp> {
    validar_id_cliente(id)?;
    Ok(json!({
        "jsonrpc": "2.0",
        "id": id.a_valor(),
        "method": "initialize",
        "params": {
            "protocolVersion": VERSION_PROTOCOLO,
            "clientCapabilities": {
                "fs": {"readTextFile": false, "writeTextFile": false},
                "terminal": false
            }
        }
    }))
}

/// Codifica la petición `session/new` con el directorio de trabajo indicado.
pub fn codificar_nueva_sesion(id: &IdRpc, cwd: &str) -> Result<Value, ErrorAcp> {
    validar_id_cliente(id)?;
    if cwd.trim().is_empty() || cwd.contains('\0') {
        return Err(entrada("cwd inválido: vacío o con carácter nulo"));
    }
    if !std::path::Path::new(cwd).is_absolute() {
        return Err(entrada("cwd inválido: debe ser una ruta absoluta"));
    }
    Ok(json!({
        "jsonrpc": "2.0",
        "id": id.a_valor(),
        "method": "session/new",
        "params": {"cwd": cwd, "mcpServers": []}
    }))
}

/// Codifica la petición `session/prompt` con un bloque de texto de usuario.
pub fn codificar_prompt(id: &IdRpc, session_id: &str, contenido: &str) -> Result<Value, ErrorAcp> {
    validar_id_cliente(id)?;
    identificador_cliente("sessionId", session_id)?;
    if contenido.trim().is_empty() {
        return Err(entrada("el contenido del prompt está vacío"));
    }
    if contenido.len() > MAX_BYTES_PROMPT {
        return Err(entrada(format!(
            "el prompt excede el máximo de {MAX_BYTES_PROMPT} bytes"
        )));
    }
    Ok(json!({
        "jsonrpc": "2.0",
        "id": id.a_valor(),
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": [{"type": "text", "text": contenido}]
        }
    }))
}

/// Codifica la notificación `session/cancel` (sin campo `id`).
pub fn codificar_cancelacion(session_id: &str) -> Result<Value, ErrorAcp> {
    identificador_cliente("sessionId", session_id)?;
    Ok(json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": {"sessionId": session_id}
    }))
}

/// Codifica la respuesta JSON-RPC a `session/request_permission` preservando `id`.
pub fn codificar_respuesta_permiso(
    id: &IdRpc,
    decision: &DecisionPermiso,
) -> Result<Value, ErrorAcp> {
    validar_id_cliente(id)?;
    let outcome = match decision {
        DecisionPermiso::Seleccionar { option_id } => {
            identificador_cliente("optionId", option_id)?;
            json!({"outcome": "selected", "optionId": option_id})
        }
        DecisionPermiso::Cancelar => json!({"outcome": "cancelled"}),
    };
    Ok(json!({
        "jsonrpc": "2.0",
        "id": id.a_valor(),
        "result": {"outcome": outcome}
    }))
}

/// Codifica una respuesta de error JSON-RPC `-32601` preservando `id`.
pub fn codificar_error_metodo_no_encontrado(id: &IdRpc, mensaje: &str) -> Result<Value, ErrorAcp> {
    validar_id_cliente(id)?;
    Ok(json!({
        "jsonrpc": "2.0",
        "id": id.a_valor(),
        "error": {"code": CODIGO_METODO_NO_ENCONTRADO, "message": mensaje}
    }))
}
