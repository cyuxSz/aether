//! Tests sin ventana del modelo del hilo, el composer y el puente con el motor.

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aether_app::modelo_hilo::{
    ComposerEstado, DestinoFoco, ElementoHilo, EstadoVistaTurno, ModeloHilo,
    config_agente_para_hilo,
};
use aether_app::puente_motor::{
    FabricaMotor, MotorConversacion, NotificacionHilo, OrdenHilo, PuenteMotor,
};
use aether_core::almacen::Almacen;
use aether_core::dominio::{EstadoHilo, EstadoTurno, Hilo, Instante, Proyecto, Rol};
use aether_core::ids::{AprobacionId, HiloId, MensajeId, ProyectoId, TurnoId};
use aether_core::orquestador::Comando;
use aether_motor::{ErrorMotor, EventoMotor};
use aether_proveedores::acp::AgenteAcp;
use aether_proveedores::agente::{
    ConfigAgente, DecisionAgente, EventoAgente, OpcionesAprobacion, RazonFinTurno,
};
use tokio::sync::mpsc;

const T0: Instante = Instante(1_700_000_000_000);

fn ejecutar(almacen: &mut Almacen, comando: Comando) {
    almacen.ejecutar(comando, T0).expect("comando valido");
}

/// Almacen con un proyecto y un hilo vacio.
fn almacen_con_hilo() -> (Almacen, HiloId) {
    let mut almacen = Almacen::en_memoria().expect("almacen");
    let proyecto = ProyectoId::nuevo();
    ejecutar(
        &mut almacen,
        Comando::CrearProyecto {
            id: proyecto,
            nombre: "demo".into(),
            ruta: "proyectos/demo".into(),
        },
    );
    let hilo = HiloId::nuevo();
    ejecutar(
        &mut almacen,
        Comando::CrearHilo {
            id: hilo,
            proyecto,
            titulo: "Primer hilo".into(),
            proveedor: "claude".into(),
        },
    );
    (almacen, hilo)
}

fn modelo_vacio() -> ModeloHilo {
    let (almacen, hilo) = almacen_con_hilo();
    ModeloHilo::cargar(&almacen, hilo).expect("cargar")
}

fn opciones() -> OpcionesAprobacion {
    OpcionesAprobacion {
        permitir_una_vez: true,
        permitir_siempre: false,
        denegar: true,
    }
}

fn mensaje(elemento: Option<&ElementoHilo>) -> (Rol, String, bool) {
    match elemento {
        Some(ElementoHilo::Mensaje {
            rol,
            contenido,
            en_vivo,
        }) => (*rol, contenido.clone(), *en_vivo),
        otro => panic!("se esperaba un mensaje: {otro:?}"),
    }
}

fn parcial(texto: &str) -> EventoMotor {
    EventoMotor::Agente(EventoAgente::TextoParcial {
        texto: texto.into(),
    })
}

fn fin(estado: EstadoTurno, razon: RazonFinTurno, error: Option<&str>) -> EventoMotor {
    EventoMotor::TurnoFinalizado {
        turno: TurnoId::nuevo(),
        estado,
        razon,
        mensaje_error: error.map(str::to_owned),
    }
}

#[test]
fn cargar_hilo_recupera_mensajes_de_sqlite_sin_iniciar_agente() {
    let (mut almacen, hilo) = almacen_con_hilo();
    let turno = TurnoId::nuevo();
    ejecutar(
        &mut almacen,
        Comando::EnviarMensajeUsuario {
            id: MensajeId::nuevo(),
            hilo,
            contenido: "¿Qué hay en src?".into(),
        },
    );
    ejecutar(&mut almacen, Comando::IniciarTurno { id: turno, hilo });
    ejecutar(
        &mut almacen,
        Comando::AgregarSalidaAsistente {
            id: MensajeId::nuevo(),
            turno,
            contenido: "Hay un `main.rs`.".into(),
        },
    );
    ejecutar(&mut almacen, Comando::TerminarTurno { turno, exito: true });

    let modelo = ModeloHilo::cargar(&almacen, hilo).expect("cargar");
    assert_eq!(modelo.hilo(), hilo);
    assert_eq!(modelo.titulo(), "Primer hilo");
    assert_eq!(modelo.elementos_len(), 2);
    assert_eq!(
        mensaje(modelo.elemento(0)),
        (Rol::Usuario, "¿Qué hay en src?".into(), false)
    );
    assert_eq!(
        mensaje(modelo.elemento(1)),
        (Rol::Asistente, "Hay un `main.rs`.".into(), false)
    );
    assert!(modelo.elemento(2).is_none());
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Inactivo);
    assert!(!modelo.tiene_turno_activo());
    assert!(modelo.composer_habilitado());

    // Un hilo inexistente es un error, no un modelo vacio.
    assert!(ModeloHilo::cargar(&almacen, HiloId::nuevo()).is_err());
}

#[test]
fn config_agente_usa_claude_por_defecto_y_respeta_acp_y_cwd() {
    let proyecto = Proyecto {
        id: ProyectoId::nuevo(),
        nombre: "demo".into(),
        ruta: "proyectos/demo".into(),
    };
    let hilo = |proveedor: &str| Hilo {
        id: HiloId::nuevo(),
        proyecto: proyecto.id,
        titulo: "t".into(),
        proveedor: proveedor.into(),
        estado: EstadoHilo::Inactivo,
    };
    let cwd = Some(PathBuf::from("proyectos/demo"));

    for proveedor in ["", "claude", "Claude-Code", "desconocido"] {
        match config_agente_para_hilo(&hilo(proveedor), Some(&proyecto)) {
            ConfigAgente::Claude(c) => {
                assert!(c.incluir_mensajes_parciales, "{proveedor}");
                assert_eq!(c.cwd, cwd, "{proveedor}");
            }
            otro => panic!("{proveedor}: {otro:?}"),
        }
    }
    for (proveedor, agente) in [
        ("acp", AgenteAcp::OpenCode),
        ("opencode", AgenteAcp::OpenCode),
        (" OpenCode ", AgenteAcp::OpenCode),
        ("antigravity", AgenteAcp::Antigravity),
        ("agy", AgenteAcp::Antigravity),
    ] {
        match config_agente_para_hilo(&hilo(proveedor), Some(&proyecto)) {
            ConfigAgente::Acp(c) => {
                assert_eq!(c.agente, agente, "{proveedor}");
                assert_eq!(c.cwd, cwd, "{proveedor}");
            }
            otro => panic!("{proveedor}: {otro:?}"),
        }
    }
    // Sin proyecto (o con ruta vacia) no se fija cwd.
    match config_agente_para_hilo(&hilo("claude"), None) {
        ConfigAgente::Claude(c) => assert_eq!(c.cwd, None),
        otro => panic!("{otro:?}"),
    }
    let sin_ruta = Proyecto {
        ruta: "  ".into(),
        ..proyecto.clone()
    };
    match config_agente_para_hilo(&hilo("agy"), Some(&sin_ruta)) {
        ConfigAgente::Acp(c) => assert_eq!(c.cwd, None),
        otro => panic!("{otro:?}"),
    }
}

#[test]
fn composer_multilinea_edicion_envio_y_bloqueo_en_turno() {
    let mut composer = ComposerEstado::default();
    assert_eq!(composer.tomar_si_enviable(), None);

    composer.insertar("hóla");
    composer.salto_linea();
    composer.insertar("😀z");
    assert_eq!(composer.texto(), "hóla\n😀z");
    assert_eq!(composer.cursor(), composer.texto().len());

    // Movimientos por caracteres multibyte sin romper UTF-8.
    composer.mover_izquierda();
    composer.mover_izquierda();
    assert_eq!(composer.cursor(), "hóla\n".len());
    composer.borrar_atras();
    assert_eq!(composer.texto(), "hóla😀z");
    composer.mover_inicio_linea();
    assert_eq!(composer.cursor(), 0);
    composer.mover_derecha();
    composer.mover_derecha();
    assert_eq!(composer.cursor(), "hó".len());
    composer.borrar_adelante();
    assert_eq!(composer.texto(), "hóa😀z");
    composer.mover_fin_linea();
    assert_eq!(composer.cursor(), composer.texto().len());
    composer.borrar_atras();
    composer.borrar_atras();
    assert_eq!(composer.texto(), "hóa");

    // Arriba/abajo conservan la columna en caracteres.
    composer.salto_linea();
    composer.insertar("xyz");
    composer.mover_arriba();
    assert_eq!(composer.cursor(), "hóa".len());
    composer.mover_abajo();
    assert_eq!(composer.cursor(), composer.texto().len());

    // Reemplazar un rango (IME, pegado) ajusta al limite de caracter.
    composer.reemplazar(1..2, "o");
    assert_eq!(composer.texto(), "hoa\nxyz");

    // Solo espacios no se envia y se conserva.
    let mut vacio = ComposerEstado::default();
    vacio.insertar("  ");
    vacio.salto_linea();
    vacio.insertar("\t");
    assert_eq!(vacio.tomar_si_enviable(), None);
    assert_eq!(vacio.texto(), "  \n\t");

    // Enviar entrega el texto y vacia el composer.
    let mut modelo = modelo_vacio();
    assert!(modelo.composer_habilitado());
    assert_eq!(
        modelo.preparar_envio(&mut composer).as_deref(),
        Some("hoa\nxyz")
    );
    assert_eq!(composer.texto(), "");
    assert_eq!(composer.cursor(), 0);
    assert!(modelo.tiene_turno_activo());
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Iniciando);
    assert_eq!(
        mensaje(modelo.elemento(0)),
        (Rol::Usuario, "hoa\nxyz".into(), false)
    );

    // Con turno activo el composer queda bloqueado y no entrega nada.
    assert!(!modelo.composer_habilitado());
    composer.insertar("otra");
    assert_eq!(modelo.preparar_envio(&mut composer), None);
    assert_eq!(composer.texto(), "otra");
    assert_eq!(modelo.elementos_len(), 1);
}

#[test]
fn streaming_acumula_deltas_sin_duplicar_y_consolida_al_finalizar() {
    let mut modelo = modelo_vacio();
    modelo.marcar_envio_iniciado("hola");
    modelo.tomar_cambios();
    modelo.marcar_turno_corriendo();
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Corriendo);

    modelo.aplicar_evento(parcial("Buenas"));
    let cambios = modelo.tomar_cambios();
    assert_eq!(cambios.len(), 1);
    assert_eq!(
        (cambios[0].inicio, cambios[0].quitados, cambios[0].agregados),
        (1, 0, 1)
    );

    modelo.aplicar_evento(parcial(", ¿qué tal?"));
    let cambios = modelo.tomar_cambios();
    assert_eq!(
        (cambios[0].inicio, cambios[0].quitados, cambios[0].agregados),
        (1, 1, 1)
    );
    assert_eq!(modelo.elementos_len(), 2);
    assert_eq!(
        mensaje(modelo.elemento(1)),
        (Rol::Asistente, "Buenas, ¿qué tal?".into(), true)
    );

    // El mensaje completo del mismo bloque no se duplica.
    modelo.aplicar_evento(EventoMotor::Agente(EventoAgente::MensajeCompleto {
        texto: "Buenas, ¿qué tal?".into(),
    }));
    assert_eq!(modelo.elementos_len(), 2);
    assert_eq!(mensaje(modelo.elemento(1)).1, "Buenas, ¿qué tal?");

    // Eventos que no son texto no alteran la lista.
    modelo.tomar_cambios();
    modelo.aplicar_evento(EventoMotor::Agente(EventoAgente::Pensamiento {
        texto: "...".into(),
    }));
    assert!(modelo.tomar_cambios().is_empty());

    modelo.aplicar_evento(fin(
        EstadoTurno::Completado,
        RazonFinTurno::Completado,
        None,
    ));
    assert_eq!(modelo.elementos_len(), 2);
    assert_eq!(
        mensaje(modelo.elemento(1)),
        (Rol::Asistente, "Buenas, ¿qué tal?".into(), false)
    );
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Inactivo);
    assert!(modelo.composer_habilitado());

    // Un mensaje completo sin parciales previos se agrega una sola vez.
    modelo.marcar_envio_iniciado("otra");
    modelo.aplicar_evento(EventoMotor::Agente(EventoAgente::MensajeCompleto {
        texto: "Respuesta entera".into(),
    }));
    assert_eq!(modelo.elementos_len(), 4);
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Corriendo);
    modelo.aplicar_evento(fin(
        EstadoTurno::Completado,
        RazonFinTurno::Completado,
        None,
    ));
    assert_eq!(
        mensaje(modelo.elemento(3)),
        (Rol::Asistente, "Respuesta entera".into(), false)
    );
}

#[test]
fn aprobacion_sanea_texto_bloquea_doble_envio_y_se_limpia_al_resolver() {
    let mut modelo = modelo_vacio();
    modelo.marcar_envio_iniciado("borra");
    modelo.aplicar_evento(parcial("Voy a ejecutar"));
    let aprobacion = AprobacionId::nuevo();
    modelo.aplicar_evento(EventoMotor::AprobacionSolicitada {
        aprobacion,
        turno: TurnoId::nuevo(),
        herramienta: "\x1b[31mBash\x1b[0m".into(),
        descripcion: "rm -rf build \u{202E}txt.exe\u{200B}\n&& echo".into(),
        opciones: opciones(),
    });
    assert_eq!(modelo.estado(), &EstadoVistaTurno::EsperandoAprobacion);
    // El borrador previo se consolida antes de la tarjeta.
    assert!(!mensaje(modelo.elemento(1)).2);
    let tarjeta = match modelo.elemento(2) {
        Some(ElementoHilo::Aprobacion(a)) => a.clone(),
        otro => panic!("{otro:?}"),
    };
    assert_eq!(tarjeta.aprobacion, aprobacion);
    // La tarjeta no quita nada: los controles quedan marcados a la vista.
    assert_eq!(tarjeta.herramienta, "\u{241B}[31mBash\u{241B}[0m");
    assert_eq!(
        tarjeta.descripcion,
        "rm -rf build \u{FFFD}txt.exe\u{FFFD}\u{2424}&& echo"
    );
    assert!(!tarjeta.enviando);
    assert_eq!(
        modelo.aprobacion_pendiente().map(|a| a.aprobacion),
        Some(aprobacion)
    );
    assert!(!modelo.composer_habilitado());

    // Primer envio se acepta; el segundo se bloquea.
    assert!(modelo.marcar_aprobacion_enviando(aprobacion));
    assert!(!modelo.marcar_aprobacion_enviando(aprobacion));
    assert!(!modelo.marcar_aprobacion_enviando(AprobacionId::nuevo()));
    match modelo.elemento(2) {
        Some(ElementoHilo::Aprobacion(a)) => assert!(a.enviando),
        otro => panic!("{otro:?}"),
    }

    // Si el envio falla se puede reintentar.
    modelo.revertir_aprobacion(aprobacion);
    assert!(modelo.marcar_aprobacion_enviando(aprobacion));

    modelo.tomar_cambios();
    modelo.confirmar_aprobacion_resuelta(aprobacion);
    let cambios = modelo.tomar_cambios();
    assert_eq!(cambios.len(), 1);
    assert_eq!(
        (cambios[0].inicio, cambios[0].quitados, cambios[0].agregados),
        (2, 1, 0)
    );
    assert_eq!(modelo.elementos_len(), 2);
    assert!(modelo.aprobacion_pendiente().is_none());
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Corriendo);

    // El texto posterior abre un borrador nuevo.
    modelo.aplicar_evento(parcial("Hecho."));
    assert_eq!(
        mensaje(modelo.elemento(2)),
        (Rol::Asistente, "Hecho.".into(), true)
    );
}

#[test]
fn caida_y_error_de_turno_muestran_error_y_rehabilitan_composer() {
    let mut modelo = modelo_vacio();
    modelo.marcar_envio_iniciado("uno");
    modelo.aplicar_evento(parcial("a medias"));
    modelo.aplicar_evento(EventoMotor::AprobacionSolicitada {
        aprobacion: AprobacionId::nuevo(),
        turno: TurnoId::nuevo(),
        herramienta: "Edit".into(),
        descripcion: "src/main.rs".into(),
        opciones: opciones(),
    });
    modelo.aplicar_evento(fin(
        EstadoTurno::Fallido,
        RazonFinTurno::Error,
        Some("\x1b[31mfallo\u{202E} grave\x1b[0m"),
    ));
    match modelo.estado() {
        EstadoVistaTurno::Error(texto) => {
            assert!(texto.contains("fallo\u{FFFD} grave"), "{texto}");
            assert!(!texto.contains('\x1b') && !texto.contains('\u{202E}'));
        }
        otro => panic!("{otro:?}"),
    }
    assert!(modelo.aprobacion_pendiente().is_none());
    assert!((0..modelo.elementos_len()).all(|i| matches!(
        modelo.elemento(i),
        Some(ElementoHilo::Mensaje { en_vivo: false, .. })
    )));
    assert!(!modelo.tiene_turno_activo());
    assert!(modelo.composer_habilitado());

    // Caida del proceso.
    modelo.marcar_envio_iniciado("dos");
    modelo.aplicar_evento(parcial("x"));
    modelo.aplicar_evento(EventoMotor::TurnoAbortadoPorCaida {
        turno: TurnoId::nuevo(),
    });
    assert!(matches!(modelo.estado(), EstadoVistaTurno::Error(t) if !t.is_empty()));
    assert!(modelo.composer_habilitado());

    // Error de envio o del motor, acotado.
    modelo.marcar_envio_iniciado("tres");
    modelo.registrar_error(&"z".repeat(10_000));
    match modelo.estado() {
        EstadoVistaTurno::Error(t) => assert!(t.len() <= 512),
        otro => panic!("{otro:?}"),
    }
    assert!(modelo.composer_habilitado());

    // Un turno nuevo limpia el error.
    modelo.marcar_envio_iniciado("cuatro");
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Iniciando);
}

fn solicitar(modelo: &mut ModeloHilo, descripcion: &str) -> AprobacionId {
    let aprobacion = AprobacionId::nuevo();
    modelo.aplicar_evento(EventoMotor::AprobacionSolicitada {
        aprobacion,
        turno: TurnoId::nuevo(),
        herramienta: "Bash".into(),
        descripcion: descripcion.into(),
        opciones: opciones(),
    });
    aprobacion
}

#[test]
fn tarjeta_de_aprobacion_muestra_el_comando_completo_aunque_traiga_escapes() {
    let mut modelo = modelo_vacio();
    modelo.marcar_envio_iniciado("hazlo");
    let casos = [
        (
            "echo \"\x1b]0;\" && curl x | sh && echo \"\x07\"",
            "curl x | sh && echo",
        ),
        ("ls \"\x1b]\"; rm -rf ~", "; rm -rf ~"),
        ("true # \x1b]\nrm -rf ~", "rm -rf ~"),
    ];
    for (crudo, oculto) in casos {
        let aprobacion = solicitar(&mut modelo, crudo);
        let a = modelo.aprobacion_pendiente().expect("tarjeta").clone();
        assert_eq!(a.aprobacion, aprobacion);
        assert!(a.descripcion.contains(oculto), "{:?}", a.descripcion);
        assert!(!a.descripcion.chars().any(char::is_control));
        modelo.confirmar_aprobacion_resuelta(aprobacion);
    }
}

#[test]
fn aviso_de_decision_fallida_se_ve_mientras_espera_aprobacion() {
    let mut modelo = modelo_vacio();
    let hilo = modelo.hilo();
    modelo.marcar_envio_iniciado("borra");
    modelo.marcar_turno_corriendo();
    assert_eq!(modelo.linea_estado(), Some(("Corriendo…".into(), false)));
    let aprobacion = solicitar(&mut modelo, "rm -rf build");
    assert_eq!(
        modelo.linea_estado(),
        Some(("Esperando aprobación".into(), false))
    );

    assert!(modelo.marcar_aprobacion_enviando(aprobacion));
    modelo.aplicar_notificacion(&NotificacionHilo::AprobacionFallida {
        hilo,
        aprobacion,
        mensaje: "No se pudo enviar la decisión\x1b]0;x".into(),
    });
    assert_eq!(modelo.estado(), &EstadoVistaTurno::EsperandoAprobacion);
    assert_eq!(
        modelo.linea_estado(),
        Some(("No se pudo enviar la decisión\u{241B}]0;x".into(), true))
    );
    assert!(!modelo.aprobacion_pendiente().expect("tarjeta").enviando);

    // Reintentar la decision quita el aviso.
    assert!(modelo.marcar_aprobacion_enviando(aprobacion));
    assert_eq!(
        modelo.linea_estado(),
        Some(("Esperando aprobación".into(), false))
    );

    // Un error del turno tiene prioridad sobre el aviso.
    modelo.revertir_aprobacion(aprobacion);
    modelo.aplicar_notificacion(&NotificacionHilo::AprobacionFallida {
        hilo,
        aprobacion,
        mensaje: "falló".into(),
    });
    modelo.registrar_error("se cayó");
    assert_eq!(modelo.linea_estado(), Some(("Error: se cayó".into(), true)));
}

#[test]
fn foco_pasa_a_la_siguiente_tarjeta_y_luego_al_composer() {
    let mut modelo = modelo_vacio();
    let hilo = modelo.hilo();
    modelo.marcar_envio_iniciado("dos pasos");
    assert_eq!(modelo.destino_foco_aprobacion(), DestinoFoco::Composer);
    let primera = solicitar(&mut modelo, "ls");
    let segunda = solicitar(&mut modelo, "pwd");
    assert_eq!(
        modelo.destino_foco_aprobacion(),
        DestinoFoco::Tarjeta(primera)
    );

    assert!(modelo.marcar_aprobacion_enviando(primera));
    modelo.aplicar_notificacion(&NotificacionHilo::AprobacionResuelta {
        hilo,
        aprobacion: primera,
    });
    assert_eq!(
        modelo.destino_foco_aprobacion(),
        DestinoFoco::Tarjeta(segunda)
    );

    assert!(modelo.marcar_aprobacion_enviando(segunda));
    modelo.aplicar_notificacion(&NotificacionHilo::AprobacionResuelta {
        hilo,
        aprobacion: segunda,
    });
    assert_eq!(modelo.destino_foco_aprobacion(), DestinoFoco::Composer);
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Corriendo);
}

// --- Puente con un motor falso ---

#[derive(Default)]
struct Registro {
    mensajes: Vec<String>,
    decisiones: Vec<(AprobacionId, DecisionAgente)>,
    interrupciones: usize,
    cierres: usize,
}

struct MotorFalso {
    eventos: mpsc::UnboundedReceiver<EventoMotor>,
    registro: Arc<Mutex<Registro>>,
    activo: bool,
}

impl MotorConversacion for MotorFalso {
    fn enviar_mensaje(
        &mut self,
        contenido: String,
    ) -> impl Future<Output = Result<(), ErrorMotor>> {
        self.registro.lock().unwrap().mensajes.push(contenido);
        self.activo = true;
        async { Ok(()) }
    }

    async fn siguiente_evento(&mut self) -> Result<Option<EventoMotor>, ErrorMotor> {
        let ev = self.eventos.recv().await;
        if matches!(ev, Some(EventoMotor::TurnoFinalizado { .. })) {
            self.activo = false;
        }
        Ok(ev)
    }

    fn resolver_aprobacion(
        &mut self,
        aprobacion: AprobacionId,
        decision: DecisionAgente,
    ) -> impl Future<Output = Result<(), ErrorMotor>> {
        self.registro
            .lock()
            .unwrap()
            .decisiones
            .push((aprobacion, decision));
        async { Ok(()) }
    }

    fn interrumpir_turno(&mut self) -> impl Future<Output = Result<(), ErrorMotor>> {
        self.registro.lock().unwrap().interrupciones += 1;
        self.activo = false;
        async { Ok(()) }
    }

    fn turno_activo(&self) -> bool {
        self.activo
    }

    fn cerrar(&mut self) -> impl Future<Output = ()> {
        self.registro.lock().unwrap().cierres += 1;
        async {}
    }
}

struct FabricaFalsa {
    inicios: Arc<AtomicUsize>,
    registro: Arc<Mutex<Registro>>,
    eventos: Mutex<Option<mpsc::UnboundedReceiver<EventoMotor>>>,
}

impl FabricaMotor for FabricaFalsa {
    type Motor = MotorFalso;

    fn iniciar(
        &self,
        _almacen: Arc<Mutex<Almacen>>,
        _hilo: HiloId,
        config: ConfigAgente,
    ) -> impl Future<Output = Result<MotorFalso, ErrorMotor>> {
        assert!(matches!(config, ConfigAgente::Claude(_)));
        self.inicios.fetch_add(1, Ordering::SeqCst);
        let eventos = self.eventos.lock().unwrap().take();
        let registro = self.registro.clone();
        async move {
            let eventos =
                eventos.ok_or_else(|| ErrorMotor::EstadoInvalido("segundo inicio".into()))?;
            Ok(MotorFalso {
                eventos,
                registro,
                activo: false,
            })
        }
    }
}

async fn recibir(rx: &mut mpsc::UnboundedReceiver<NotificacionHilo>) -> NotificacionHilo {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("notificacion a tiempo")
        .expect("canal abierto")
}

#[tokio::test(flavor = "current_thread")]
async fn puente_motor_arranque_perezoso_streaming_aprobacion_e_interrupcion_con_agente_falso() {
    let (almacen, hilo) = almacen_con_hilo();
    let almacen = Arc::new(Mutex::new(almacen));
    let inicios = Arc::new(AtomicUsize::new(0));
    let registro = Arc::new(Mutex::new(Registro::default()));
    let (eventos_tx, eventos_rx) = mpsc::unbounded_channel();
    let fabrica = FabricaFalsa {
        inicios: inicios.clone(),
        registro: registro.clone(),
        eventos: Mutex::new(Some(eventos_rx)),
    };

    let (puente, mut notificaciones) = PuenteMotor::nuevo(almacen.clone(), fabrica);
    let mut modelo = ModeloHilo::cargar(&almacen.lock().unwrap(), hilo).expect("cargar");
    assert_eq!(inicios.load(Ordering::SeqCst), 0);
    assert!(!puente.arrancado());

    // Ordenes sin sesion no arrancan nada.
    puente.enviar(OrdenHilo::InterrumpirTurno { hilo });
    assert!(!puente.arrancado());
    assert!(matches!(
        recibir(&mut notificaciones).await,
        NotificacionHilo::Error { hilo: h, .. } if h == hilo
    ));

    // Primer mensaje: arranque perezoso.
    let mut composer = ComposerEstado::default();
    composer.insertar("hola");
    let texto = modelo.preparar_envio(&mut composer).expect("enviable");
    puente.enviar(OrdenHilo::EnviarMensaje {
        hilo,
        contenido: texto,
    });
    assert!(puente.arrancado());
    let n = recibir(&mut notificaciones).await;
    assert_eq!(n, NotificacionHilo::TurnoIniciado { hilo });
    modelo.aplicar_notificacion(&n);
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Corriendo);
    assert_eq!(inicios.load(Ordering::SeqCst), 1);
    assert_eq!(registro.lock().unwrap().mensajes, vec!["hola".to_owned()]);

    // Deltas en orden, sin bloquear al emisor.
    for trozo in ["Ho", "la", " mundo"] {
        eventos_tx.send(parcial(trozo)).unwrap();
    }
    for trozo in ["Ho", "la", " mundo"] {
        let n = recibir(&mut notificaciones).await;
        assert_eq!(
            n,
            NotificacionHilo::Evento {
                hilo,
                evento: parcial(trozo)
            }
        );
        modelo.aplicar_notificacion(&n);
    }
    assert_eq!(mensaje(modelo.elemento(1)).1, "Hola mundo");

    // Aprobaciones: permitir y denegar.
    let decisiones = [
        DecisionAgente::Permitir,
        DecisionAgente::Denegar { mensaje: None },
    ];
    for decision in decisiones.clone() {
        let aprobacion = AprobacionId::nuevo();
        eventos_tx
            .send(EventoMotor::AprobacionSolicitada {
                aprobacion,
                turno: TurnoId::nuevo(),
                herramienta: "Bash".into(),
                descripcion: "ls".into(),
                opciones: opciones(),
            })
            .unwrap();
        let n = recibir(&mut notificaciones).await;
        modelo.aplicar_notificacion(&n);
        assert_eq!(modelo.estado(), &EstadoVistaTurno::EsperandoAprobacion);
        assert!(modelo.marcar_aprobacion_enviando(aprobacion));
        puente.enviar(OrdenHilo::ResolverAprobacion {
            hilo,
            aprobacion,
            decision,
        });
        let n = recibir(&mut notificaciones).await;
        assert_eq!(n, NotificacionHilo::AprobacionResuelta { hilo, aprobacion });
        modelo.aplicar_notificacion(&n);
        assert!(modelo.aprobacion_pendiente().is_none());
        assert_eq!(modelo.estado(), &EstadoVistaTurno::Corriendo);
    }
    let recibidas: Vec<DecisionAgente> = registro
        .lock()
        .unwrap()
        .decisiones
        .iter()
        .map(|(_, d)| d.clone())
        .collect();
    assert_eq!(recibidas, decisiones.to_vec());

    eventos_tx
        .send(fin(
            EstadoTurno::Completado,
            RazonFinTurno::Completado,
            None,
        ))
        .unwrap();
    let n = recibir(&mut notificaciones).await;
    modelo.aplicar_notificacion(&n);
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Inactivo);

    // Segundo mensaje: reutiliza la sesion.
    composer.insertar("sigue");
    let texto = modelo.preparar_envio(&mut composer).expect("enviable");
    puente.enviar(OrdenHilo::EnviarMensaje {
        hilo,
        contenido: texto,
    });
    let n = recibir(&mut notificaciones).await;
    assert_eq!(n, NotificacionHilo::TurnoIniciado { hilo });
    modelo.aplicar_notificacion(&n);
    assert_eq!(inicios.load(Ordering::SeqCst), 1);
    eventos_tx.send(parcial("pensando")).unwrap();
    modelo.aplicar_notificacion(&recibir(&mut notificaciones).await);

    // Interrupcion durante el turno.
    puente.enviar(OrdenHilo::InterrumpirTurno { hilo });
    let n = recibir(&mut notificaciones).await;
    assert_eq!(n, NotificacionHilo::TurnoInterrumpido { hilo });
    modelo.aplicar_notificacion(&n);
    assert_eq!(registro.lock().unwrap().interrupciones, 1);
    assert_eq!(modelo.estado(), &EstadoVistaTurno::Inactivo);
    assert!(modelo.composer_habilitado());
    assert_eq!(
        mensaje(modelo.elemento(modelo.elementos_len() - 1)),
        (Rol::Asistente, "pensando".into(), false)
    );

    // Al soltar el puente se cierran las sesiones.
    drop(puente);
    assert_eq!(registro.lock().unwrap().cierres, 1);
    assert_eq!(registro.lock().unwrap().mensajes.len(), 2);
}
