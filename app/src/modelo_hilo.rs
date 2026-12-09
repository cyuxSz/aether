//! Modelo de la conversacion de un hilo, sin depender de la ventana.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aether_core::almacen::{Almacen, ErrorAlmacen};
use aether_core::dominio::{EstadoTurno, Hilo, Proyecto, Rol};
use aether_core::ids::{AprobacionId, HiloId};
use aether_core::orquestador::ErrorDecision;
use aether_motor::EventoMotor;
use aether_proveedores::acp::ConfigAcp;
use aether_proveedores::agente::{ConfigAgente, EventoAgente, RazonFinTurno};
use aether_proveedores::claude::ConfigClaude;
use unicode_segmentation::UnicodeSegmentation;

use crate::formato::sanear_linea_agente;
use crate::markdown::{DocumentoMarkdown, parsear_markdown};
use crate::puente_motor::NotificacionHilo;

/// Longitud maxima de los textos de estado y error.
const MAX_BYTES_ESTADO: usize = 300;
/// Longitud maxima del nombre de herramienta en una tarjeta de aprobacion.
const MAX_BYTES_HERRAMIENTA: usize = 120;
/// Longitud maxima de la descripcion en una tarjeta de aprobacion.
const MAX_BYTES_DESCRIPCION: usize = 2_000;
/// Tiempo minimo entre dos interpretaciones del mensaje que se sigue recibiendo.
pub const INTERVALO_REPARSEO_STREAMING: Duration = Duration::from_millis(80);
/// Tope de bytes de un mensaje que se interpreta como Markdown.
pub const MAX_BYTES_MARKDOWN: usize = 256 * 1024;
/// Mensajes de seguimiento que se pueden dejar en cola a la vez.
pub const MAX_COLA_SEGUIMIENTO_UI: usize = 8;
/// Tope de bytes del texto que se acumula en el mensaje que se sigue recibiendo.
pub const MAX_BYTES_EN_VIVO: usize = 1024 * 1024;

/// Configuracion del agente a partir del proveedor del hilo y la ruta del proyecto.
///
/// Un proveedor vacio o desconocido usa Claude Code con mensajes parciales.
pub fn config_agente_para_hilo(hilo: &Hilo, proyecto: Option<&Proyecto>) -> ConfigAgente {
    let cwd = proyecto
        .map(|p| p.ruta.trim())
        .filter(|r| !r.is_empty())
        .map(PathBuf::from);
    match hilo.proveedor.trim().to_lowercase().as_str() {
        "acp" | "opencode" => ConfigAgente::Acp(ConfigAcp {
            cwd,
            ..ConfigAcp::opencode()
        }),
        "antigravity" | "agy" => ConfigAgente::Acp(ConfigAcp {
            cwd,
            ..ConfigAcp::antigravity()
        }),
        _ => ConfigAgente::Claude(ConfigClaude {
            cwd,
            incluir_mensajes_parciales: true,
            ..ConfigClaude::default()
        }),
    }
}

/// Estado del turno tal como se muestra en la vista.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EstadoVistaTurno {
    Inactivo,
    Iniciando,
    Corriendo,
    EsperandoAprobacion,
    /// Ultimo turno fallido, con el texto ya saneado.
    Error(String),
}

impl EstadoVistaTurno {
    pub fn es_activo(&self) -> bool {
        matches!(
            self,
            Self::Iniciando | Self::Corriendo | Self::EsperandoAprobacion
        )
    }
}

/// Solicitud de aprobacion visible en la conversacion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AprobacionPendiente {
    pub aprobacion: AprobacionId,
    pub herramienta: String,
    pub descripcion: String,
    /// La decision ya se despacho y se espera su confirmacion.
    pub enviando: bool,
}

/// Destino del foco de teclado cuando cambian las tarjetas de aprobacion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DestinoFoco {
    /// Botones de la primera tarjeta pendiente.
    Tarjeta(AprobacionId),
    /// Sin tarjetas pendientes, el composer.
    Composer,
}

/// Identificador de un mensaje de seguimiento en cola.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SeguimientoId(pub u64);

/// Mensaje redactado durante un turno que espera a que el turno termine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MensajeEnCola {
    pub id: SeguimientoId,
    pub contenido: String,
    /// El turno se corto antes de despacharlo: solo se envia a mano.
    pub en_pausa: bool,
}

/// Resultado de pulsar Enviar en el composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccionEnvio {
    /// Sin turno en curso: el texto se envia al agente ya.
    EnviarAhora(String),
    /// Con turno en curso: el texto espera en la cola.
    Encolado(SeguimientoId),
}

/// Elemento de la lista de la conversacion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ElementoHilo {
    Mensaje {
        rol: Rol,
        contenido: String,
        /// Borrador del asistente que sigue recibiendo texto.
        en_vivo: bool,
    },
    Aprobacion(AprobacionPendiente),
}

/// Reemplazo de `quitados` elementos desde `inicio` por `agregados` nuevos.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Empalme {
    pub inicio: usize,
    pub quitados: usize,
    pub agregados: usize,
}

impl Empalme {
    pub fn rango_viejo(&self) -> Range<usize> {
        self.inicio..self.inicio + self.quitados
    }
}

/// Texto del composer con seleccion, en offsets de bytes siempre en limite UTF-8.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposerEstado {
    texto: String,
    seleccion: Range<usize>,
    invertida: bool,
    marcado: Option<Range<usize>>,
}

impl ComposerEstado {
    pub fn texto(&self) -> &str {
        &self.texto
    }

    pub fn esta_vacio(&self) -> bool {
        self.texto.is_empty()
    }

    /// Posicion del cursor (extremo activo de la seleccion).
    pub fn cursor(&self) -> usize {
        if self.invertida {
            self.seleccion.start
        } else {
            self.seleccion.end
        }
    }

    pub fn seleccion(&self) -> Range<usize> {
        self.seleccion.clone()
    }

    pub fn seleccion_invertida(&self) -> bool {
        self.invertida
    }

    pub fn marcado(&self) -> Option<Range<usize>> {
        self.marcado.clone()
    }

    /// Mayor limite de caracter que no pasa de `i` ni del final del texto.
    pub fn piso(&self, mut i: usize) -> usize {
        i = i.min(self.texto.len());
        while !self.texto.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    fn techo(&self, mut i: usize) -> usize {
        i = i.min(self.texto.len());
        while !self.texto.is_char_boundary(i) {
            i += 1;
        }
        i
    }

    /// Offset en UTF-16 del byte `byte`, llevado antes al limite de caracter anterior.
    pub fn a_utf16(&self, byte: usize) -> usize {
        self.texto[..self.piso(byte)].encode_utf16().count()
    }

    /// Offset en bytes, siempre en limite de caracter, del offset UTF-16 `utf16`.
    ///
    /// Un offset que cae en medio de un par sustituto avanza al caracter siguiente.
    pub fn desde_utf16(&self, utf16: usize) -> usize {
        let mut cuenta = 0;
        for (i, c) in self.texto.char_indices() {
            if cuenta >= utf16 {
                return i;
            }
            cuenta += c.len_utf16();
        }
        self.texto.len()
    }

    fn ajustar(&self, rango: Range<usize>) -> Range<usize> {
        let inicio = self.piso(rango.start.min(rango.end));
        let fin = self.techo(rango.end.max(rango.start));
        inicio..fin
    }

    /// Inicio del grafema que termina en `i`: un emoji compuesto o una letra
    /// con acentos combinados cuentan como un solo paso.
    fn anterior(&self, i: usize) -> usize {
        self.texto[..i]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(j, _)| j)
    }

    /// Fin del grafema que empieza en `i`.
    fn siguiente(&self, i: usize) -> usize {
        self.texto[i..]
            .graphemes(true)
            .next()
            .map_or(i, |g| i + g.len())
    }

    /// Coloca el cursor en `i` (ajustado a limite de caracter) sin seleccion.
    pub fn colocar_cursor(&mut self, i: usize) {
        let i = self.piso(i);
        self.seleccion = i..i;
        self.invertida = false;
    }

    /// Extiende la seleccion hasta `i` desde el extremo fijo.
    pub fn seleccionar_hasta(&mut self, i: usize) {
        let i = self.piso(i);
        let fijo = if self.invertida {
            self.seleccion.end
        } else {
            self.seleccion.start
        };
        if i < fijo {
            self.seleccion = i..fijo;
            self.invertida = true;
        } else {
            self.seleccion = fijo..i;
            self.invertida = false;
        }
    }

    pub fn seleccionar_todo(&mut self) {
        self.seleccion = 0..self.texto.len();
        self.invertida = false;
    }

    /// Reemplaza `rango` (ajustado a limites de caracter) y deja el cursor detras.
    pub fn reemplazar(&mut self, rango: Range<usize>, nuevo: &str) {
        let rango = self.ajustar(rango);
        self.texto.replace_range(rango.clone(), nuevo);
        self.marcado = None;
        self.colocar_cursor(rango.start + nuevo.len());
    }

    /// Reemplazo de composicion (IME): el texto nuevo queda marcado.
    pub fn reemplazar_y_marcar(
        &mut self,
        rango: Option<Range<usize>>,
        nuevo: &str,
        seleccion_relativa: Option<Range<usize>>,
    ) {
        let rango = self.ajustar(
            rango
                .or_else(|| self.marcado.clone())
                .unwrap_or_else(|| self.seleccion.clone()),
        );
        self.texto.replace_range(rango.clone(), nuevo);
        self.marcado = (!nuevo.is_empty()).then(|| rango.start..rango.start + nuevo.len());
        match seleccion_relativa {
            Some(rel) => {
                let s = self.ajustar(rango.start + rel.start..rango.start + rel.end);
                self.seleccion = s;
                self.invertida = false;
            }
            None => self.colocar_cursor(rango.start + nuevo.len()),
        }
    }

    pub fn desmarcar(&mut self) {
        self.marcado = None;
    }

    /// Escribe sobre la composicion o la seleccion actual.
    pub fn insertar(&mut self, nuevo: &str) {
        let rango = self
            .marcado
            .clone()
            .unwrap_or_else(|| self.seleccion.clone());
        self.reemplazar(rango, nuevo);
    }

    pub fn salto_linea(&mut self) {
        self.insertar("\n");
    }

    pub fn borrar_atras(&mut self) {
        if self.seleccion.is_empty() {
            let fin = self.seleccion.end;
            self.reemplazar(self.anterior(fin)..fin, "");
        } else {
            self.reemplazar(self.seleccion.clone(), "");
        }
    }

    pub fn borrar_adelante(&mut self) {
        if self.seleccion.is_empty() {
            let inicio = self.seleccion.start;
            self.reemplazar(inicio..self.siguiente(inicio), "");
        } else {
            self.reemplazar(self.seleccion.clone(), "");
        }
    }

    pub fn mover_izquierda(&mut self) {
        let destino = if self.seleccion.is_empty() {
            self.anterior(self.seleccion.start)
        } else {
            self.seleccion.start
        };
        self.colocar_cursor(destino);
    }

    pub fn mover_derecha(&mut self) {
        let destino = if self.seleccion.is_empty() {
            self.siguiente(self.seleccion.end)
        } else {
            self.seleccion.end
        };
        self.colocar_cursor(destino);
    }

    fn inicio_linea(&self, i: usize) -> usize {
        self.texto[..i].rfind('\n').map_or(0, |j| j + 1)
    }

    fn fin_linea(&self, i: usize) -> usize {
        let Some(j) = self.texto[i..].find('\n') else {
            return self.texto.len();
        };
        // "\r\n" es un solo grafema: la línea termina antes del '\r'.
        if j > 0 && self.texto.as_bytes()[i + j - 1] == b'\r' {
            i + j - 1
        } else {
            i + j
        }
    }

    pub fn mover_inicio_linea(&mut self) {
        self.colocar_cursor(self.inicio_linea(self.cursor()));
    }

    pub fn mover_fin_linea(&mut self) {
        self.colocar_cursor(self.fin_linea(self.cursor()));
    }

    /// Offset en la linea que empieza en `inicio` tras `columna` grafemas.
    fn en_columna(&self, inicio: usize, columna: usize) -> usize {
        let fin = self.fin_linea(inicio);
        self.texto[inicio..fin]
            .grapheme_indices(true)
            .nth(columna)
            .map_or(fin, |(j, _)| inicio + j)
    }

    fn columna(&self, i: usize) -> usize {
        self.texto[self.inicio_linea(i)..i].graphemes(true).count()
    }

    pub fn mover_arriba(&mut self) {
        let cursor = self.cursor();
        let inicio = self.inicio_linea(cursor);
        if inicio == 0 {
            self.colocar_cursor(0);
            return;
        }
        let columna = self.columna(cursor);
        let previa = self.inicio_linea(inicio - 1);
        self.colocar_cursor(self.en_columna(previa, columna));
    }

    pub fn mover_abajo(&mut self) {
        let cursor = self.cursor();
        let fin = self.fin_linea(cursor);
        if fin == self.texto.len() {
            self.colocar_cursor(fin);
            return;
        }
        let columna = self.columna(cursor);
        let salto = if self.texto[fin..].starts_with("\r\n") {
            2
        } else {
            1
        };
        self.colocar_cursor(self.en_columna(fin + salto, columna));
    }

    pub fn vaciar(&mut self) {
        *self = Self::default();
    }

    /// Entrega el texto y vacia el composer, salvo que este vacio o sea solo espacios.
    pub fn tomar_si_enviable(&mut self) -> Option<String> {
        if self.texto.trim().is_empty() {
            return None;
        }
        let texto = std::mem::take(&mut self.texto);
        self.vaciar();
        Some(texto)
    }
}

/// Conversacion visible de un hilo y estado de su turno.
#[derive(Clone, Debug)]
pub struct ModeloHilo {
    hilo: HiloId,
    titulo: String,
    elementos: Vec<ElementoHilo>,
    estado: EstadoVistaTurno,
    en_vivo: Option<usize>,
    aviso: Option<String>,
    cambios: Vec<Empalme>,
    /// Markdown interpretado por elemento, solo cuando se pide para dibujarlo.
    documentos: Vec<Option<Arc<DocumentoMarkdown>>>,
    /// Ultima vez que se interpreto el borrador en vivo.
    ultimo_parseo_vivo: Option<Instant>,
    /// El borrador en vivo cambio desde su ultima interpretacion.
    vivo_sucio: bool,
    /// El borrador en vivo llego a [`MAX_BYTES_EN_VIVO`] y ya no crece.
    vivo_truncado: bool,
    parseos: usize,
    cola: Vec<MensajeEnCola>,
    siguiente_seguimiento: u64,
    admite_inyeccion: bool,
}

impl ModeloHilo {
    /// Lee el hilo y sus mensajes del almacen; no inicia ningun agente.
    pub fn cargar(almacen: &Almacen, hilo: HiloId) -> Result<Self, ErrorAlmacen> {
        let estado = almacen.estado();
        let datos = estado
            .hilo(hilo)
            .ok_or(ErrorAlmacen::Decision(ErrorDecision::HiloNoExiste(hilo)))?;
        let titulo = datos.titulo.clone();
        let admite_inyeccion = config_agente_para_hilo(datos, estado.proyecto(datos.proyecto))
            .capacidades()
            .steering;
        let elementos: Vec<ElementoHilo> = almacen
            .mensajes_de_hilo(hilo)?
            .into_iter()
            .map(|m| ElementoHilo::Mensaje {
                rol: m.rol,
                contenido: m.contenido,
                en_vivo: false,
            })
            .collect();
        Ok(Self {
            hilo,
            titulo,
            documentos: vec![None; elementos.len()],
            elementos,
            estado: EstadoVistaTurno::Inactivo,
            en_vivo: None,
            aviso: None,
            cambios: Vec::new(),
            ultimo_parseo_vivo: None,
            vivo_sucio: false,
            vivo_truncado: false,
            parseos: 0,
            cola: Vec::new(),
            siguiente_seguimiento: 0,
            admite_inyeccion,
        })
    }

    pub fn hilo(&self) -> HiloId {
        self.hilo
    }

    pub fn titulo(&self) -> &str {
        &self.titulo
    }

    pub fn estado(&self) -> &EstadoVistaTurno {
        &self.estado
    }

    /// Aviso pasajero (por ejemplo, una decision que no se pudo enviar).
    pub fn aviso(&self) -> Option<&str> {
        self.aviso.as_deref()
    }

    /// Texto de la cabecera y si se muestra como alerta.
    ///
    /// Un aviso tiene prioridad sobre el estado del turno, salvo un error.
    pub fn linea_estado(&self) -> Option<(String, bool)> {
        let texto = match &self.estado {
            EstadoVistaTurno::Error(e) => return Some((format!("Error: {e}"), true)),
            _ if self.aviso.is_some() => return self.aviso.clone().map(|a| (a, true)),
            EstadoVistaTurno::Inactivo => return None,
            EstadoVistaTurno::Iniciando => "Iniciando…",
            EstadoVistaTurno::Corriendo => "Corriendo…",
            EstadoVistaTurno::EsperandoAprobacion => "Esperando aprobación",
        };
        Some((texto.to_owned(), false))
    }

    /// A donde debe ir el foco que estaba en los botones de una tarjeta.
    pub fn destino_foco_aprobacion(&self) -> DestinoFoco {
        self.aprobacion_pendiente()
            .map_or(DestinoFoco::Composer, |a| {
                DestinoFoco::Tarjeta(a.aprobacion)
            })
    }

    pub fn elementos_len(&self) -> usize {
        self.elementos.len()
    }

    pub fn elemento(&self, i: usize) -> Option<&ElementoHilo> {
        self.elementos.get(i)
    }

    pub fn tiene_turno_activo(&self) -> bool {
        self.estado.es_activo()
    }

    /// El composer siempre admite redactar; con turno activo, lo enviado se encola.
    pub fn composer_habilitado(&self) -> bool {
        true
    }

    /// El proveedor del hilo acepta mensajes del usuario a mitad de turno.
    pub fn admite_inyeccion_en_vivo(&self) -> bool {
        self.admite_inyeccion
    }

    /// Indice del borrador del asistente que sigue recibiendo texto.
    pub fn indice_en_vivo(&self) -> Option<usize> {
        self.en_vivo
    }

    /// Veces que se interpreto Markdown desde que se cargo el hilo.
    pub fn parseos_realizados(&self) -> usize {
        self.parseos
    }

    /// Markdown del mensaje del asistente `i`, interpretado la primera vez que se pide.
    ///
    /// El borrador en vivo se reinterpreta como mucho una vez cada
    /// [`INTERVALO_REPARSEO_STREAMING`]; entretanto se devuelve la ultima version.
    pub fn documento_markdown(
        &mut self,
        i: usize,
        ahora: Instant,
    ) -> Option<Arc<DocumentoMarkdown>> {
        let Some(ElementoHilo::Mensaje {
            rol: Rol::Asistente,
            contenido,
            ..
        }) = self.elementos.get(i)
        else {
            return None;
        };
        let es_vivo = self.en_vivo == Some(i);
        let cache = self.documentos.get(i).cloned().flatten();
        if let Some(doc) = &cache {
            let vigente = !es_vivo
                || !self.vivo_sucio
                || self
                    .ultimo_parseo_vivo
                    .is_some_and(|t| ahora < t + INTERVALO_REPARSEO_STREAMING);
            if vigente {
                return Some(doc.clone());
            }
        }
        let doc = Arc::new(parsear_markdown(contenido, MAX_BYTES_MARKDOWN));
        self.parseos += 1;
        if let Some(hueco) = self.documentos.get_mut(i) {
            *hueco = Some(doc.clone());
        }
        if es_vivo {
            self.ultimo_parseo_vivo = Some(ahora);
            self.vivo_sucio = false;
        }
        Some(doc)
    }

    /// Cuanto falta para poder reinterpretar el borrador en vivo, si cambio.
    pub fn proximo_reparseo_vivo(&self, ahora: Instant) -> Option<Duration> {
        let i = self.en_vivo?;
        if !self.vivo_sucio || self.documentos.get(i)?.is_none() {
            return None;
        }
        let ultimo = self.ultimo_parseo_vivo?;
        Some((ultimo + INTERVALO_REPARSEO_STREAMING).saturating_duration_since(ahora))
    }

    /// Mensajes de seguimiento que esperan, en orden de envio.
    pub fn cola_seguimiento(&self) -> &[MensajeEnCola] {
        &self.cola
    }

    /// Hay mensajes en cola detenidos por un turno que no termino bien.
    pub fn cola_en_pausa(&self) -> bool {
        self.cola.iter().any(|m| m.en_pausa)
    }

    /// Quita un mensaje de la cola sin enviarlo.
    pub fn cancelar_seguimiento(&mut self, id: SeguimientoId) -> bool {
        let Some(i) = self.cola.iter().position(|m| m.id == id) else {
            return false;
        };
        self.cola.remove(i);
        if self.aviso.as_deref() == Some(aviso_cola_llena().as_str()) {
            self.aviso = None;
        }
        true
    }

    /// Con el turno cerrado bien, saca el primer mensaje en cola y lo registra
    /// como enviado. Los mensajes en pausa no salen solos.
    pub fn despachar_siguiente_seguimiento(&mut self) -> Option<String> {
        if self.tiene_turno_activo() {
            return None;
        }
        let i = self.cola.iter().position(|m| !m.en_pausa)?;
        let mensaje = self.cola.remove(i);
        self.marcar_envio_iniciado(&mensaje.contenido);
        Some(mensaje.contenido)
    }

    /// Envia a mano un mensaje de la cola cuando no hay turno en curso.
    pub fn enviar_seguimiento_en_pausa(&mut self, id: SeguimientoId) -> Option<String> {
        if self.tiene_turno_activo() {
            return None;
        }
        let i = self.cola.iter().position(|m| m.id == id)?;
        let mensaje = self.cola.remove(i);
        self.marcar_envio_iniciado(&mensaje.contenido);
        Some(mensaje.contenido)
    }

    /// Primera tarjeta de aprobacion visible.
    pub fn aprobacion_pendiente(&self) -> Option<&AprobacionPendiente> {
        self.elementos.iter().find_map(|e| match e {
            ElementoHilo::Aprobacion(a) => Some(a),
            ElementoHilo::Mensaje { .. } => None,
        })
    }

    /// Cambios de la lista desde la ultima llamada, en orden de aplicacion.
    pub fn tomar_cambios(&mut self) -> Vec<Empalme> {
        std::mem::take(&mut self.cambios)
    }

    fn anotar(&mut self, inicio: usize, quitados: usize, agregados: usize) {
        self.cambios.push(Empalme {
            inicio,
            quitados,
            agregados,
        });
    }

    fn empujar(&mut self, elemento: ElementoHilo) -> usize {
        let i = self.elementos.len();
        self.elementos.push(elemento);
        self.documentos.push(None);
        self.anotar(i, 0, 1);
        i
    }

    fn quitar(&mut self, i: usize) {
        self.elementos.remove(i);
        self.documentos.remove(i);
        self.anotar(i, 1, 0);
        self.en_vivo = match self.en_vivo {
            Some(v) if v == i => None,
            Some(v) if v > i => Some(v - 1),
            otro => otro,
        };
    }

    /// Cierra el borrador en vivo; si quedo vacio, lo quita.
    fn consolidar_en_vivo(&mut self) {
        let Some(i) = self.en_vivo.take() else {
            return;
        };
        if let Some(ElementoHilo::Mensaje {
            contenido, en_vivo, ..
        }) = self.elementos.get_mut(i)
        {
            if contenido.trim().is_empty() {
                self.elementos.remove(i);
                self.documentos.remove(i);
                self.anotar(i, 1, 0);
            } else {
                *en_vivo = false;
                // El texto final se interpreta de nuevo en cuanto se dibuje.
                self.documentos[i] = None;
                self.anotar(i, 1, 1);
            }
        }
        self.ultimo_parseo_vivo = None;
        self.vivo_sucio = false;
        self.vivo_truncado = false;
    }

    fn quitar_aprobaciones(&mut self) {
        for i in (0..self.elementos.len()).rev() {
            if matches!(self.elementos[i], ElementoHilo::Aprobacion(_)) {
                self.quitar(i);
            }
        }
    }

    /// Cierra el turno visible. Si no termino bien, lo encolado queda en pausa.
    fn cerrar_turno(&mut self, estado: EstadoVistaTurno, completado: bool) {
        self.consolidar_en_vivo();
        self.quitar_aprobaciones();
        self.estado = estado;
        if !completado {
            for m in &mut self.cola {
                m.en_pausa = true;
            }
        }
    }

    fn error(texto: &str) -> EstadoVistaTurno {
        let texto = sanear_linea_agente(texto, MAX_BYTES_ESTADO);
        let texto = if texto.trim().is_empty() {
            "Error desconocido".to_owned()
        } else {
            texto
        };
        EstadoVistaTurno::Error(texto)
    }

    fn marcar_corriendo_si_inicia(&mut self) {
        if self.estado == EstadoVistaTurno::Iniciando {
            self.estado = EstadoVistaTurno::Corriendo;
        }
    }

    /// Toma el texto del composer: sin turno en curso lo registra como enviado
    /// y, con turno en curso, lo deja en la cola de seguimiento.
    ///
    /// Devuelve `None` si el texto no es enviable o la cola esta llena; en ese
    /// caso el texto se queda en el composer. Mientras el motor no admita
    /// dirigir un turno en curso, lo redactado durante el turno siempre se encola.
    pub fn preparar_envio(&mut self, composer: &mut ComposerEstado) -> Option<AccionEnvio> {
        if composer.texto().trim().is_empty() {
            return None;
        }
        if !self.tiene_turno_activo() {
            let texto = composer.tomar_si_enviable()?;
            self.marcar_envio_iniciado(&texto);
            return Some(AccionEnvio::EnviarAhora(texto));
        }
        if self.cola.len() >= MAX_COLA_SEGUIMIENTO_UI {
            self.aviso = Some(aviso_cola_llena());
            return None;
        }
        let contenido = composer.tomar_si_enviable()?;
        let id = SeguimientoId(self.siguiente_seguimiento);
        self.siguiente_seguimiento += 1;
        self.cola.push(MensajeEnCola {
            id,
            contenido,
            en_pausa: false,
        });
        Some(AccionEnvio::Encolado(id))
    }

    /// Agrega el mensaje del usuario y deja el turno en `Iniciando`.
    pub fn marcar_envio_iniciado(&mut self, contenido: &str) {
        self.consolidar_en_vivo();
        self.aviso = None;
        self.empujar(ElementoHilo::Mensaje {
            rol: Rol::Usuario,
            contenido: contenido.to_owned(),
            en_vivo: false,
        });
        self.estado = EstadoVistaTurno::Iniciando;
    }

    /// El agente acepto el mensaje.
    pub fn marcar_turno_corriendo(&mut self) {
        self.marcar_corriendo_si_inicia();
    }

    /// Aplica un evento del motor a la conversacion visible.
    pub fn aplicar_evento(&mut self, evento: EventoMotor) {
        match evento {
            EventoMotor::Agente(EventoAgente::TextoParcial { texto }) => {
                if texto.is_empty() {
                    return;
                }
                self.marcar_corriendo_si_inicia();
                if let Some(i) = self.en_vivo
                    && let Some(ElementoHilo::Mensaje { contenido, .. }) = self.elementos.get_mut(i)
                {
                    if self.vivo_truncado {
                        return;
                    }
                    self.vivo_truncado = anadir_con_tope(contenido, &texto);
                    self.vivo_sucio = true;
                    self.anotar(i, 1, 1);
                    return;
                }
                let mut contenido = String::new();
                let truncado = anadir_con_tope(&mut contenido, &texto);
                let i = self.empujar(ElementoHilo::Mensaje {
                    rol: Rol::Asistente,
                    contenido,
                    en_vivo: true,
                });
                self.en_vivo = Some(i);
                self.ultimo_parseo_vivo = None;
                self.vivo_sucio = false;
                self.vivo_truncado = truncado;
            }
            EventoMotor::Agente(EventoAgente::MensajeCompleto { texto }) => {
                self.marcar_corriendo_si_inicia();
                if let Some(i) = self.en_vivo
                    && let Some(ElementoHilo::Mensaje { contenido, .. }) = self.elementos.get_mut(i)
                {
                    // Mismo bloque ya recibido por partes: se queda la version completa.
                    if !texto.trim().is_empty() {
                        *contenido = texto;
                        self.anotar(i, 1, 1);
                    }
                    self.consolidar_en_vivo();
                    return;
                }
                if !texto.trim().is_empty() {
                    self.empujar(ElementoHilo::Mensaje {
                        rol: Rol::Asistente,
                        contenido: texto,
                        en_vivo: false,
                    });
                }
            }
            EventoMotor::AprobacionSolicitada {
                aprobacion,
                herramienta,
                descripcion,
                ..
            } => {
                self.consolidar_en_vivo();
                self.empujar(ElementoHilo::Aprobacion(AprobacionPendiente {
                    aprobacion,
                    herramienta: sanear_linea_agente(&herramienta, MAX_BYTES_HERRAMIENTA),
                    descripcion: sanear_linea_agente(&descripcion, MAX_BYTES_DESCRIPCION),
                    enviando: false,
                }));
                self.estado = EstadoVistaTurno::EsperandoAprobacion;
            }
            EventoMotor::TurnoFinalizado {
                estado,
                razon,
                mensaje_error,
                ..
            } => {
                let completado = estado == EstadoTurno::Completado;
                let nuevo = match estado {
                    EstadoTurno::Completado | EstadoTurno::Cancelado => EstadoVistaTurno::Inactivo,
                    _ => {
                        let texto = mensaje_error.unwrap_or_else(|| texto_razon(&razon));
                        Self::error(&texto)
                    }
                };
                self.cerrar_turno(nuevo, completado);
            }
            EventoMotor::TurnoAbortadoPorCaida { .. } => {
                self.cerrar_turno(Self::error("El agente terminó de forma inesperada."), false);
            }
            // La cuota es del proveedor, no del hilo: la vista del hilo no la muestra.
            EventoMotor::Agente(_)
            | EventoMotor::CuotaActualizada { .. }
            | EventoMotor::AvisoCuota { .. } => {}
        }
    }

    /// Marca la tarjeta como enviada. `false` si no existe o ya se envio.
    pub fn marcar_aprobacion_enviando(&mut self, aprobacion: AprobacionId) -> bool {
        for e in &mut self.elementos {
            if let ElementoHilo::Aprobacion(a) = e
                && a.aprobacion == aprobacion
            {
                if a.enviando {
                    return false;
                }
                a.enviando = true;
                self.aviso = None;
                return true;
            }
        }
        false
    }

    /// La decision no llego al agente: la tarjeta vuelve a admitir otra.
    pub fn revertir_aprobacion(&mut self, aprobacion: AprobacionId) {
        if let Some(i) = self.indice_aprobacion(aprobacion)
            && let ElementoHilo::Aprobacion(a) = &mut self.elementos[i]
        {
            a.enviando = false;
            self.anotar(i, 1, 1);
        }
    }

    fn indice_aprobacion(&self, aprobacion: AprobacionId) -> Option<usize> {
        self.elementos
            .iter()
            .position(|e| matches!(e, ElementoHilo::Aprobacion(a) if a.aprobacion == aprobacion))
    }

    /// Quita la tarjeta ya resuelta; sin mas pendientes el turno sigue corriendo.
    pub fn confirmar_aprobacion_resuelta(&mut self, aprobacion: AprobacionId) {
        if let Some(i) = self.indice_aprobacion(aprobacion) {
            self.quitar(i);
        }
        if self.aprobacion_pendiente().is_none()
            && self.estado == EstadoVistaTurno::EsperandoAprobacion
        {
            self.estado = EstadoVistaTurno::Corriendo;
        }
    }

    /// El turno se interrumpio a pedido del usuario.
    pub fn marcar_interrumpido(&mut self) {
        if self.tiene_turno_activo() {
            self.cerrar_turno(EstadoVistaTurno::Inactivo, false);
        }
    }

    /// Cierra el turno visible con un error saneado y acotado.
    pub fn registrar_error(&mut self, mensaje: &str) {
        self.cerrar_turno(Self::error(mensaje), false);
    }

    /// Aplica un aviso del puente con el motor.
    pub fn aplicar_notificacion(&mut self, notificacion: &NotificacionHilo) {
        match notificacion {
            NotificacionHilo::TurnoIniciado { .. } => self.marcar_turno_corriendo(),
            NotificacionHilo::Evento { evento, .. } => self.aplicar_evento(evento.clone()),
            NotificacionHilo::AprobacionResuelta { aprobacion, .. } => {
                self.confirmar_aprobacion_resuelta(*aprobacion);
            }
            NotificacionHilo::AprobacionFallida {
                aprobacion,
                mensaje,
                ..
            } => {
                self.revertir_aprobacion(*aprobacion);
                self.aviso = Some(sanear_linea_agente(mensaje, MAX_BYTES_ESTADO));
            }
            NotificacionHilo::TurnoInterrumpido { .. } => self.marcar_interrumpido(),
            NotificacionHilo::Error { mensaje, .. } => self.registrar_error(mensaje),
            NotificacionHilo::SesionCerrada { .. } => {
                if self.tiene_turno_activo() {
                    self.registrar_error("La sesión del agente terminó.");
                }
            }
        }
    }
}

/// Agrega `texto` sin pasar de [`MAX_BYTES_EN_VIVO`]. Si no cabe entero, corta en
/// limite de caracter, cierra con `…` y devuelve `true`.
fn anadir_con_tope(contenido: &mut String, texto: &str) -> bool {
    let libre = MAX_BYTES_EN_VIVO.saturating_sub(contenido.len());
    if texto.len() <= libre {
        contenido.push_str(texto);
        return false;
    }
    let mut corte = libre;
    while !texto.is_char_boundary(corte) {
        corte -= 1;
    }
    contenido.push_str(&texto[..corte]);
    contenido.push('…');
    true
}

fn aviso_cola_llena() -> String {
    format!("La cola admite {MAX_COLA_SEGUIMIENTO_UI} mensajes; espera o cancela alguno.")
}

fn texto_razon(razon: &RazonFinTurno) -> String {
    match razon {
        RazonFinTurno::Completado | RazonFinTurno::Cancelado => "El turno terminó.".into(),
        RazonFinTurno::Error => "El turno falló.".into(),
        RazonFinTurno::Rechazo => "El agente rechazó la petición.".into(),
        RazonFinTurno::LimiteTokens => "Se alcanzó el límite de tokens.".into(),
        RazonFinTurno::Otro(texto) => format!("El turno terminó: {texto}"),
    }
}
