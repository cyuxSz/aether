//! Tests del dominio y del orquestador puro.

use aether_core::dominio::{
    Aprobacion, EstadoAprobacion, EstadoCuota, EstadoHilo, EstadoTurno, Instante, Mensaje, Rol,
    Turno, UMBRAL_AVISO_CUOTA_PCT,
};
use aether_core::ids::{AprobacionId, HiloId, MensajeId, ProyectoId, TurnoId};
use aether_core::orquestador::{
    Comando, ErrorDecision, Estado, Evento, HistoricoDecision, aplicar, decidir,
    decidir_con_historico,
};

const T0: Instante = Instante(1_700_000_000_000);
const T1: Instante = Instante(1_700_000_005_000);

fn ejecutar(estado: &mut Estado, comando: Comando, ahora: Instante) -> Vec<Evento> {
    let eventos = decidir(estado, &comando, ahora).expect("comando valido");
    for evento in &eventos {
        aplicar(estado, evento);
    }
    eventos
}

fn tipos(eventos: &[Evento]) -> Vec<&'static str> {
    eventos.iter().map(Evento::tipo).collect()
}

/// Estado con un proyecto y un hilo.
fn base() -> (Estado, ProyectoId, HiloId) {
    let mut estado = Estado::default();
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    ejecutar(
        &mut estado,
        Comando::CrearProyecto {
            id: proyecto,
            nombre: "aether".into(),
            ruta: "C:/proyectos/aether".into(),
        },
        T0,
    );
    ejecutar(
        &mut estado,
        Comando::CrearHilo {
            id: hilo,
            proyecto,
            titulo: "Primer hilo".into(),
            proveedor: "claude".into(),
        },
        T0,
    );
    (estado, proyecto, hilo)
}

/// Estado con un turno corriendo en el hilo base.
fn con_turno() -> (Estado, HiloId, TurnoId) {
    let (mut estado, _, hilo) = base();
    let turno = TurnoId::nuevo();
    ejecutar(&mut estado, Comando::IniciarTurno { id: turno, hilo }, T0);
    (estado, hilo, turno)
}

/// Estado con un turno esperando una aprobacion pendiente.
fn con_aprobacion() -> (Estado, HiloId, TurnoId, AprobacionId) {
    let (mut estado, hilo, turno) = con_turno();
    let aprobacion = AprobacionId::nuevo();
    ejecutar(
        &mut estado,
        Comando::PedirAprobacion {
            id: aprobacion,
            turno,
            descripcion: "Ejecutar cargo test".into(),
        },
        T0,
    );
    (estado, hilo, turno, aprobacion)
}

// ---------- ids, tiempos y tipos de dominio ----------

#[test]
fn ids_son_uuid_v7_distintos_y_serializan_como_texto() {
    let a = ProyectoId::nuevo();
    let b = ProyectoId::nuevo();
    assert_ne!(a, b);
    let texto = a.to_string();
    assert_eq!(texto.len(), 36, "formato con guiones: {texto}");
    assert_eq!(&texto[14..15], "7", "debe ser UUID v7: {texto}");
    assert_eq!(
        serde_json::to_string(&a).unwrap(),
        format!("\"{texto}\""),
        "serde transparente"
    );
    let leido: ProyectoId = serde_json::from_str(&format!("\"{texto}\"")).unwrap();
    assert_eq!(leido, a);
    let parseado: ProyectoId = texto.parse().unwrap();
    assert_eq!(parseado, a);
    assert!("no-es-uuid".parse::<ProyectoId>().is_err());
    for t in [
        HiloId::nuevo().to_string(),
        TurnoId::nuevo().to_string(),
        MensajeId::nuevo().to_string(),
        AprobacionId::nuevo().to_string(),
    ] {
        assert_eq!(&t[14..15], "7", "debe ser UUID v7: {t}");
    }
}

#[test]
fn instante_es_ms_utc_desde_epoch() {
    let antes = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let ahora = Instante::ahora();
    let despues = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    assert!(antes <= ahora.0 && ahora.0 <= despues);
    assert_eq!(serde_json::to_string(&T0).unwrap(), "1700000000000");
}

#[test]
fn desde_system_time_usa_valores_fijos_y_signo_correcto() {
    use std::time::{Duration, UNIX_EPOCH};
    assert_eq!(Instante::desde_system_time(UNIX_EPOCH), Instante(0));
    assert_eq!(
        Instante::desde_system_time(UNIX_EPOCH + Duration::from_millis(1500)),
        Instante(1500)
    );
    assert_eq!(
        Instante::desde_system_time(UNIX_EPOCH - Duration::from_millis(1000)),
        Instante(-1000)
    );
}

#[test]
fn tipos_de_dominio_hacen_roundtrip_json_con_estados_en_snake_case() {
    let turno = Turno {
        id: TurnoId::nuevo(),
        hilo: HiloId::nuevo(),
        estado: EstadoTurno::EsperandoAprobacion,
        inicio: T0,
        fin: None,
    };
    let json = serde_json::to_string(&turno).unwrap();
    assert!(json.contains("\"esperando_aprobacion\""), "{json}");
    assert_eq!(serde_json::from_str::<Turno>(&json).unwrap(), turno);

    let mensaje = Mensaje {
        id: MensajeId::nuevo(),
        hilo: HiloId::nuevo(),
        turno: Some(turno.id),
        rol: Rol::Herramienta,
        contenido: "salida".into(),
        creado: T1,
    };
    let json = serde_json::to_string(&mensaje).unwrap();
    assert!(json.contains("\"herramienta\""), "{json}");
    assert_eq!(serde_json::from_str::<Mensaje>(&json).unwrap(), mensaje);

    let aprobacion = Aprobacion {
        id: AprobacionId::nuevo(),
        turno: turno.id,
        descripcion: "borrar archivo".into(),
        estado: EstadoAprobacion::Pendiente,
    };
    let json = serde_json::to_string(&aprobacion).unwrap();
    assert!(json.contains("\"pendiente\""), "{json}");
    assert_eq!(
        serde_json::from_str::<Aprobacion>(&json).unwrap(),
        aprobacion
    );

    assert!(EstadoTurno::Completado.es_terminal());
    assert!(EstadoTurno::Fallido.es_terminal());
    assert!(EstadoTurno::Cancelado.es_terminal());
    assert!(!EstadoTurno::Pendiente.es_terminal());
    assert!(!EstadoTurno::Corriendo.es_terminal());
    assert!(!EstadoTurno::EsperandoAprobacion.es_terminal());
}

#[test]
fn eventos_serializan_con_campo_tipo() {
    let (estado, _, hilo) = base();
    let eventos = decidir(
        &estado,
        &Comando::IniciarTurno {
            id: TurnoId::nuevo(),
            hilo,
        },
        T0,
    )
    .unwrap();
    let json = serde_json::to_value(&eventos[0]).unwrap();
    assert_eq!(json["tipo"], "turno_iniciado");
    let vuelta: Evento = serde_json::from_value(json).unwrap();
    assert_eq!(vuelta, eventos[0]);
}

// ---------- decidir puro + aplicar ----------

#[test]
fn decidir_es_puro_y_determinista() {
    let (estado, hilo, _) = con_turno();
    let copia = estado.clone();
    let comando = Comando::EnviarMensajeUsuario {
        id: MensajeId::nuevo(),
        hilo,
        contenido: "hola".into(),
    };
    let a = decidir(&estado, &comando, T1).unwrap();
    let b = decidir(&estado, &comando, T1).unwrap();
    assert_eq!(a, b);
    assert_eq!(estado, copia, "decidir no muta el estado");
}

#[test]
fn crear_proyecto_y_hilo_se_proyectan() {
    let (estado, proyecto, hilo) = base();
    let p = estado.proyecto(proyecto).expect("proyecto proyectado");
    assert_eq!(p.nombre, "aether");
    assert_eq!(p.ruta, "C:/proyectos/aether");
    let h = estado.hilo(hilo).expect("hilo proyectado");
    assert_eq!(h.proyecto, proyecto);
    assert_eq!(h.titulo, "Primer hilo");
    assert_eq!(h.proveedor, "claude");
    assert_eq!(h.estado, EstadoHilo::Inactivo);
}

#[test]
fn enviar_mensaje_de_usuario_produce_mensaje_agregado() {
    let (estado, _, hilo) = base();
    let id = MensajeId::nuevo();
    let eventos = decidir(
        &estado,
        &Comando::EnviarMensajeUsuario {
            id,
            hilo,
            contenido: "hola".into(),
        },
        T1,
    )
    .unwrap();
    assert_eq!(
        eventos,
        vec![Evento::MensajeAgregado {
            mensaje: Mensaje {
                id,
                hilo,
                turno: None,
                rol: Rol::Usuario,
                contenido: "hola".into(),
                creado: T1,
            }
        }]
    );
}

#[test]
fn flujo_de_turno_completo() {
    let (mut estado, hilo, turno) = con_turno();
    let t = estado.turno(turno).unwrap();
    assert_eq!(t.estado, EstadoTurno::Corriendo);
    assert_eq!(t.inicio, T0);
    assert_eq!(t.fin, None);
    assert_eq!(estado.hilo(hilo).unwrap().estado, EstadoHilo::Ocupado);
    assert_eq!(estado.turno_activo(hilo).map(|t| t.id), Some(turno));

    let salida = MensajeId::nuevo();
    let eventos = ejecutar(
        &mut estado,
        Comando::AgregarSalidaAsistente {
            id: salida,
            turno,
            contenido: "listo".into(),
        },
        T1,
    );
    assert_eq!(
        eventos,
        vec![Evento::MensajeAgregado {
            mensaje: Mensaje {
                id: salida,
                hilo,
                turno: Some(turno),
                rol: Rol::Asistente,
                contenido: "listo".into(),
                creado: T1,
            }
        }]
    );

    let aprobacion = AprobacionId::nuevo();
    let eventos = ejecutar(
        &mut estado,
        Comando::PedirAprobacion {
            id: aprobacion,
            turno,
            descripcion: "Ejecutar cargo test".into(),
        },
        T1,
    );
    assert_eq!(tipos(&eventos), ["aprobacion_solicitada"]);
    assert_eq!(
        estado.turno(turno).unwrap().estado,
        EstadoTurno::EsperandoAprobacion
    );
    assert_eq!(
        estado.aprobacion(aprobacion).unwrap().estado,
        EstadoAprobacion::Pendiente
    );

    let eventos = ejecutar(
        &mut estado,
        Comando::ResolverAprobacion {
            id: aprobacion,
            aprobada: true,
        },
        T1,
    );
    assert_eq!(
        eventos,
        vec![Evento::AprobacionResuelta {
            aprobacion,
            turno,
            estado: EstadoAprobacion::Aprobada,
        }]
    );
    assert!(estado.aprobacion(aprobacion).is_none());
    assert_eq!(estado.turno(turno).unwrap().estado, EstadoTurno::Corriendo);

    let eventos = ejecutar(
        &mut estado,
        Comando::TerminarTurno { turno, exito: true },
        T1,
    );
    assert_eq!(
        eventos,
        vec![Evento::TurnoTerminado {
            turno,
            hilo,
            estado: EstadoTurno::Completado,
            fin: T1,
        }]
    );
    assert!(estado.turno(turno).is_none());
    assert_eq!(estado.hilo(hilo).unwrap().estado, EstadoHilo::Inactivo);
    assert!(estado.turno_activo(hilo).is_none());
}

#[test]
fn resolver_rechazando_devuelve_el_turno_a_corriendo() {
    let (mut estado, _, turno, aprobacion) = con_aprobacion();
    let eventos = ejecutar(
        &mut estado,
        Comando::ResolverAprobacion {
            id: aprobacion,
            aprobada: false,
        },
        T1,
    );
    assert_eq!(
        eventos,
        vec![Evento::AprobacionResuelta {
            aprobacion,
            turno,
            estado: EstadoAprobacion::Rechazada,
        }]
    );
    assert!(estado.aprobacion(aprobacion).is_none());
    assert_eq!(estado.turno(turno).unwrap().estado, EstadoTurno::Corriendo);
}

#[test]
fn terminar_sin_exito_marca_fallido() {
    let (mut estado, hilo, turno) = con_turno();
    let eventos = ejecutar(
        &mut estado,
        Comando::TerminarTurno {
            turno,
            exito: false,
        },
        T1,
    );
    assert_eq!(
        eventos,
        vec![Evento::TurnoTerminado {
            turno,
            hilo,
            estado: EstadoTurno::Fallido,
            fin: T1,
        }]
    );
    assert!(estado.turno(turno).is_none());
    assert_eq!(estado.hilo(hilo).unwrap().estado, EstadoHilo::Inactivo);
}

#[test]
fn cancelar_rechaza_aprobaciones_pendientes_y_termina_el_turno() {
    let (mut estado, hilo, turno, aprobacion) = con_aprobacion();
    let eventos = ejecutar(&mut estado, Comando::CancelarTurno { turno }, T1);
    assert_eq!(
        eventos,
        vec![
            Evento::AprobacionResuelta {
                aprobacion,
                turno,
                estado: EstadoAprobacion::Rechazada,
            },
            Evento::TurnoTerminado {
                turno,
                hilo,
                estado: EstadoTurno::Cancelado,
                fin: T1,
            },
        ]
    );
    assert!(estado.aprobacion(aprobacion).is_none());
    assert!(estado.turno(turno).is_none());
    assert!(estado.turno_activo(hilo).is_none());
}

#[test]
fn tras_terminar_se_puede_iniciar_otro_turno() {
    let (mut estado, hilo, turno) = con_turno();
    ejecutar(
        &mut estado,
        Comando::TerminarTurno { turno, exito: true },
        T1,
    );
    let otro = TurnoId::nuevo();
    ejecutar(&mut estado, Comando::IniciarTurno { id: otro, hilo }, T1);
    assert_eq!(estado.turno_activo(hilo).map(|t| t.id), Some(otro));
}

// ---------- reglas de validacion ----------

fn error(estado: &Estado, comando: Comando) -> ErrorDecision {
    decidir(estado, &comando, T1).expect_err("el comando debe rechazarse")
}

/// Rechazo cuando la entidad cerrada ya no esta en memoria y solo se conoce su
/// estado persistido.
fn error_con(estado: &Estado, historico: HistoricoDecision, comando: Comando) -> ErrorDecision {
    decidir_con_historico(estado, &historico, &comando, T1).expect_err("el comando debe rechazarse")
}

#[test]
fn rechaza_proyecto_duplicado_o_con_campos_vacios() {
    let (estado, proyecto, _) = base();
    let e = error(
        &estado,
        Comando::CrearProyecto {
            id: proyecto,
            nombre: "otro".into(),
            ruta: "C:/otro".into(),
        },
    );
    assert!(matches!(e, ErrorDecision::ProyectoYaExiste { .. }), "{e:?}");
    let e = error(
        &estado,
        Comando::CrearProyecto {
            id: ProyectoId::nuevo(),
            nombre: "  ".into(),
            ruta: "C:/otro".into(),
        },
    );
    assert!(matches!(e, ErrorDecision::NombreVacio { .. }), "{e:?}");
    let e = error(
        &estado,
        Comando::CrearProyecto {
            id: ProyectoId::nuevo(),
            nombre: "otro".into(),
            ruta: "".into(),
        },
    );
    assert!(matches!(e, ErrorDecision::RutaVacia { .. }), "{e:?}");
}

#[test]
fn rechaza_hilo_de_proyecto_inexistente_o_duplicado() {
    let (estado, proyecto, hilo) = base();
    let e = error(
        &estado,
        Comando::CrearHilo {
            id: HiloId::nuevo(),
            proyecto: ProyectoId::nuevo(),
            titulo: "x".into(),
            proveedor: "claude".into(),
        },
    );
    assert!(matches!(e, ErrorDecision::ProyectoNoExiste { .. }), "{e:?}");
    let e = error(
        &estado,
        Comando::CrearHilo {
            id: hilo,
            proyecto,
            titulo: "x".into(),
            proveedor: "claude".into(),
        },
    );
    assert!(matches!(e, ErrorDecision::HiloYaExiste { .. }), "{e:?}");
}

#[test]
fn rechaza_mensaje_vacio_o_en_hilo_inexistente() {
    let (estado, _, hilo) = base();
    let e = error(
        &estado,
        Comando::EnviarMensajeUsuario {
            id: MensajeId::nuevo(),
            hilo,
            contenido: " \n ".into(),
        },
    );
    assert!(matches!(e, ErrorDecision::ContenidoVacio { .. }), "{e:?}");
    let e = error(
        &estado,
        Comando::EnviarMensajeUsuario {
            id: MensajeId::nuevo(),
            hilo: HiloId::nuevo(),
            contenido: "hola".into(),
        },
    );
    assert!(matches!(e, ErrorDecision::HiloNoExiste { .. }), "{e:?}");
}

#[test]
fn rechaza_iniciar_turno_si_ya_hay_uno_activo_en_el_hilo() {
    let (estado, hilo, _) = con_turno();
    let e = error(
        &estado,
        Comando::IniciarTurno {
            id: TurnoId::nuevo(),
            hilo,
        },
    );
    assert!(
        matches!(e, ErrorDecision::TurnoActivoEnHilo { .. }),
        "{e:?}"
    );

    let (estado, hilo, _, _) = con_aprobacion();
    let e = error(
        &estado,
        Comando::IniciarTurno {
            id: TurnoId::nuevo(),
            hilo,
        },
    );
    assert!(
        matches!(e, ErrorDecision::TurnoActivoEnHilo { .. }),
        "esperando aprobacion tambien cuenta como activo: {e:?}"
    );
}

#[test]
fn rechaza_turno_en_hilo_inexistente_o_con_id_duplicado() {
    let (estado, _, _) = con_turno();
    let e = error(
        &estado,
        Comando::IniciarTurno {
            id: TurnoId::nuevo(),
            hilo: HiloId::nuevo(),
        },
    );
    assert!(matches!(e, ErrorDecision::HiloNoExiste { .. }), "{e:?}");

    // Mismo id de turno en otro hilo del mismo proyecto.
    let (mut estado2, proyecto, hilo) = base();
    let turno = TurnoId::nuevo();
    ejecutar(&mut estado2, Comando::IniciarTurno { id: turno, hilo }, T0);
    let otro_hilo = HiloId::nuevo();
    ejecutar(
        &mut estado2,
        Comando::CrearHilo {
            id: otro_hilo,
            proyecto,
            titulo: "otro".into(),
            proveedor: "claude".into(),
        },
        T0,
    );
    let e = error(
        &estado2,
        Comando::IniciarTurno {
            id: turno,
            hilo: otro_hilo,
        },
    );
    assert!(matches!(e, ErrorDecision::TurnoYaExiste { .. }), "{e:?}");
}

#[test]
fn rechaza_salida_o_aprobacion_si_el_turno_no_esta_corriendo() {
    let (estado, _, turno, _) = con_aprobacion();
    let e = error(
        &estado,
        Comando::AgregarSalidaAsistente {
            id: MensajeId::nuevo(),
            turno,
            contenido: "x".into(),
        },
    );
    assert!(matches!(e, ErrorDecision::TurnoNoCorriendo { .. }), "{e:?}");
    let e = error(
        &estado,
        Comando::PedirAprobacion {
            id: AprobacionId::nuevo(),
            turno,
            descripcion: "otra".into(),
        },
    );
    assert!(matches!(e, ErrorDecision::TurnoNoCorriendo { .. }), "{e:?}");
    let e = error(&estado, Comando::TerminarTurno { turno, exito: true });
    assert!(matches!(e, ErrorDecision::TurnoNoCorriendo { .. }), "{e:?}");

    let e = error(
        &estado,
        Comando::AgregarSalidaAsistente {
            id: MensajeId::nuevo(),
            turno: TurnoId::nuevo(),
            contenido: "x".into(),
        },
    );
    assert!(matches!(e, ErrorDecision::TurnoNoExiste { .. }), "{e:?}");
}

#[test]
fn rechaza_resolver_aprobacion_inexistente_o_ya_resuelta() {
    let (mut estado, _, _, aprobacion) = con_aprobacion();
    let e = error(
        &estado,
        Comando::ResolverAprobacion {
            id: AprobacionId::nuevo(),
            aprobada: true,
        },
    );
    assert!(
        matches!(e, ErrorDecision::AprobacionNoExiste { .. }),
        "{e:?}"
    );

    ejecutar(
        &mut estado,
        Comando::ResolverAprobacion {
            id: aprobacion,
            aprobada: true,
        },
        T1,
    );
    let e = error_con(
        &estado,
        HistoricoDecision {
            turno: None,
            aprobacion: Some(EstadoAprobacion::Aprobada),
        },
        Comando::ResolverAprobacion {
            id: aprobacion,
            aprobada: false,
        },
    );
    assert!(
        matches!(e, ErrorDecision::AprobacionYaResuelta { .. }),
        "{e:?}"
    );
}

#[test]
fn rechaza_aprobacion_con_id_duplicado() {
    let (mut estado, _, turno, aprobacion) = con_aprobacion();
    ejecutar(
        &mut estado,
        Comando::ResolverAprobacion {
            id: aprobacion,
            aprobada: true,
        },
        T1,
    );
    let e = error_con(
        &estado,
        HistoricoDecision {
            turno: None,
            aprobacion: Some(EstadoAprobacion::Aprobada),
        },
        Comando::PedirAprobacion {
            id: aprobacion,
            turno,
            descripcion: "repetida".into(),
        },
    );
    assert!(
        matches!(e, ErrorDecision::AprobacionYaExiste { .. }),
        "{e:?}"
    );
}

#[test]
fn rechaza_terminar_o_cancelar_un_turno_ya_terminado() {
    let (mut estado, _, turno) = con_turno();
    ejecutar(
        &mut estado,
        Comando::TerminarTurno { turno, exito: true },
        T1,
    );
    let terminado = HistoricoDecision {
        turno: Some(EstadoTurno::Completado),
        aprobacion: None,
    };
    let e = error_con(&estado, terminado, Comando::CancelarTurno { turno });
    assert!(matches!(e, ErrorDecision::TurnoYaTerminado { .. }), "{e:?}");
    let e = error_con(
        &estado,
        terminado,
        Comando::TerminarTurno {
            turno,
            exito: false,
        },
    );
    assert!(matches!(e, ErrorDecision::TurnoYaTerminado { .. }), "{e:?}");
    let e = error(
        &estado,
        Comando::CancelarTurno {
            turno: TurnoId::nuevo(),
        },
    );
    assert!(matches!(e, ErrorDecision::TurnoNoExiste { .. }), "{e:?}");
}

#[test]
fn rechaza_aprobacion_con_descripcion_vacia_o_en_blanco() {
    let (estado, _, turno) = con_turno();
    for descripcion in ["", "  \n\t "] {
        let e = error(
            &estado,
            Comando::PedirAprobacion {
                id: AprobacionId::nuevo(),
                turno,
                descripcion: descripcion.into(),
            },
        );
        assert!(matches!(e, ErrorDecision::ContenidoVacio { .. }), "{e:?}");
    }
}

// ---------- cuotas por proveedor ----------

fn lectura(proveedor: &str, usado_pct: Option<u8>, agotada: bool) -> Comando {
    Comando::ActualizarCuota {
        proveedor: proveedor.into(),
        usado_pct,
        ventana: None,
        reinicio: None,
        agotada,
        costo_usd: None,
    }
}

fn avisos(eventos: &[Evento]) -> usize {
    eventos
        .iter()
        .filter(|e| matches!(e, Evento::AvisoCuota { .. }))
        .count()
}

#[test]
fn estado_cuota_roundtrip_json() {
    let completa = EstadoCuota {
        proveedor: "claude".into(),
        usado_pct: Some(88),
        ventana: Some("seven_day".into()),
        reinicio: Some(Instante(1_796_400_000_000)),
        agotada: false,
        costo_usd: Some(0.25),
        actualizado: T0,
    };
    let json = serde_json::to_string(&completa).unwrap();
    assert_eq!(
        serde_json::from_str::<EstadoCuota>(&json).unwrap(),
        completa
    );

    let minima: EstadoCuota =
        serde_json::from_str(r#"{"proveedor":"opencode","actualizado":1700000000000}"#).unwrap();
    assert_eq!(
        minima,
        EstadoCuota {
            proveedor: "opencode".into(),
            usado_pct: None,
            ventana: None,
            reinicio: None,
            agotada: false,
            costo_usd: None,
            actualizado: T0,
        }
    );

    let evento = Evento::AvisoCuota {
        cuota: completa.clone(),
        umbral_pct: UMBRAL_AVISO_CUOTA_PCT,
    };
    assert_eq!(evento.tipo(), "aviso_cuota");
    let json = serde_json::to_string(&evento).unwrap();
    assert!(json.contains("\"tipo\":\"aviso_cuota\""));
    assert_eq!(serde_json::from_str::<Evento>(&json).unwrap(), evento);
    assert_eq!(
        Evento::CuotaActualizada { cuota: completa }.tipo(),
        "cuota_actualizada"
    );
}

#[test]
fn actualizar_cuota_rechaza_proveedor_vacio_porcentaje_mayor_100_y_costo_invalido() {
    let estado = Estado::default();
    assert_eq!(
        decidir(&estado, &lectura("  ", Some(10), false), T0),
        Err(ErrorDecision::NombreVacio { campo: "proveedor" })
    );
    assert_eq!(
        decidir(&estado, &lectura("claude", Some(101), false), T0),
        Err(ErrorDecision::PorcentajeInvalido(101))
    );
    for costo in [f64::NAN, f64::INFINITY, -0.01] {
        let comando = Comando::ActualizarCuota {
            proveedor: "claude".into(),
            usado_pct: None,
            ventana: None,
            reinicio: None,
            agotada: false,
            costo_usd: Some(costo),
        };
        assert_eq!(
            decidir(&estado, &comando, T0),
            Err(ErrorDecision::CostoInvalido)
        );
    }
    assert!(decidir(&estado, &lectura("claude", Some(100), false), T0).is_ok());
}

#[test]
fn actualizar_cuota_emite_aviso_solo_al_cruzar_80_y_al_pasar_a_agotada() {
    let mut estado = Estado::default();

    let ev = ejecutar(&mut estado, lectura("claude", Some(50), false), T0);
    assert_eq!(tipos(&ev), vec!["cuota_actualizada"]);

    let ev = ejecutar(&mut estado, lectura("claude", Some(80), false), T0);
    assert_eq!(tipos(&ev), vec!["cuota_actualizada", "aviso_cuota"]);
    match &ev[1] {
        Evento::AvisoCuota { cuota, umbral_pct } => {
            assert_eq!(*umbral_pct, 80);
            assert_eq!(cuota.usado_pct, Some(80));
        }
        otro => panic!("se esperaba AvisoCuota, llego {otro:?}"),
    }

    let ev = ejecutar(&mut estado, lectura("claude", Some(88), false), T0);
    assert_eq!(avisos(&ev), 0);

    let ev = ejecutar(&mut estado, lectura("claude", None, true), T1);
    assert_eq!(avisos(&ev), 1);
    let cuota = estado.cuota("claude").unwrap();
    assert!(cuota.agotada);
    assert_eq!(cuota.usado_pct, Some(88));

    let ev = ejecutar(&mut estado, lectura("claude", None, true), T1);
    assert_eq!(avisos(&ev), 0);

    let ev = ejecutar(&mut estado, lectura("claude", Some(10), false), T1);
    assert_eq!(avisos(&ev), 0);
    let cuota = estado.cuota("claude").unwrap();
    assert!(!cuota.agotada);
    assert_eq!(cuota.usado_pct, Some(10));

    let ev = ejecutar(&mut estado, lectura("claude", Some(85), false), T1);
    assert_eq!(avisos(&ev), 1);

    // Cruce del umbral y agotamiento a la vez: un solo aviso.
    let ev = ejecutar(&mut estado, lectura("opencode", Some(100), true), T1);
    assert_eq!(avisos(&ev), 1);
}

#[test]
fn actualizar_cuota_parcial_de_costo_conserva_porcentaje_y_reinicio() {
    let mut estado = Estado::default();
    let reinicio = Instante(1_796_400_000_000);
    ejecutar(
        &mut estado,
        Comando::ActualizarCuota {
            proveedor: "claude".into(),
            usado_pct: Some(72),
            ventana: Some("five_hour".into()),
            reinicio: Some(reinicio),
            agotada: false,
            costo_usd: None,
        },
        T0,
    );
    let ev = ejecutar(
        &mut estado,
        Comando::ActualizarCuota {
            proveedor: "claude".into(),
            usado_pct: None,
            ventana: None,
            reinicio: None,
            agotada: false,
            costo_usd: Some(0.5),
        },
        T1,
    );
    assert_eq!(avisos(&ev), 0);
    let cuota = estado.cuota("claude").unwrap();
    assert_eq!(cuota.usado_pct, Some(72));
    assert_eq!(cuota.reinicio, Some(reinicio));
    assert_eq!(cuota.ventana.as_deref(), Some("five_hour"));
    assert_eq!(cuota.costo_usd, Some(0.5));
    assert_eq!(cuota.actualizado, T1);

    // Una lectura completa sin reinicio limpia el reinicio vencido y conserva el costo.
    ejecutar(&mut estado, lectura("claude", Some(5), false), T1);
    let cuota = estado.cuota("claude").unwrap();
    assert_eq!(cuota.reinicio, None);
    assert_eq!(cuota.costo_usd, Some(0.5));
}

#[test]
fn actualizar_cuota_normaliza_nombre_de_proveedor() {
    let mut estado = Estado::default();
    ejecutar(&mut estado, lectura(" Claude ", Some(30), false), T0);
    ejecutar(&mut estado, lectura("claude", Some(40), false), T1);
    assert_eq!(estado.cuotas().len(), 1);
    let cuota = estado.cuota("CLAUDE").unwrap();
    assert_eq!(cuota.proveedor, "claude");
    assert_eq!(cuota.usado_pct, Some(40));
    // El tamano del estado no cuenta las cuotas.
    assert_eq!(estado.tamano().proyectos, 0);
}
