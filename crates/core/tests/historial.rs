//! Tests del historial paginado, la salida de herramientas bajo demanda, los
//! indices usados por las consultas y la migracion a v5.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use aether_core::almacen::{
    Almacen, MAX_PAGINA_MENSAJES, MAX_RESUMEN_HERRAMIENTA, MensajeHistorial, PaginaMensajes,
};
use aether_core::dominio::{Instante, Mensaje, Rol};
use aether_core::ids::{HiloId, MensajeId, ProyectoId, TurnoId};
use aether_core::orquestador::{Comando, Evento};

const T0: Instante = Instante(1_700_000_000_000);
const VERSION_ACTUAL: i64 = 5;
const FIXTURE_V4: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/v4.sqlite");

/// BD dentro de un directorio temporal propio del test; se borra al soltarse.
struct BdTemporal(PathBuf);

impl BdTemporal {
    fn nueva(nombre: &str) -> Self {
        static CONTADOR: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "aether-historial-{}-{}-{nanos}-{nombre}",
            std::process::id(),
            CONTADOR.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&dir).expect("directorio temporal nuevo");
        BdTemporal(dir.join("bd.db"))
    }

    /// Copia de la BD v4 creada con el esquema anterior.
    fn desde_fixture_v4(nombre: &str) -> Self {
        let bd = Self::nueva(nombre);
        std::fs::copy(FIXTURE_V4, &bd.0).expect("copiar fixture v4");
        bd
    }
}

impl Drop for BdTemporal {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn crear_hilo(
    almacen: &mut Almacen,
    proyecto: Option<ProyectoId>,
) -> (ProyectoId, HiloId, TurnoId) {
    let proyecto = match proyecto {
        Some(p) => p,
        None => {
            let p = ProyectoId::nuevo();
            almacen
                .ejecutar(
                    Comando::CrearProyecto {
                        id: p,
                        nombre: "aether".into(),
                        ruta: "C:/proyectos/aether".into(),
                    },
                    T0,
                )
                .unwrap();
            p
        }
    };
    let hilo = HiloId::nuevo();
    let turno = TurnoId::nuevo();
    almacen
        .ejecutar_varios(
            &[
                Comando::CrearHilo {
                    id: hilo,
                    proyecto,
                    titulo: "Hilo largo".into(),
                    proveedor: "claude".into(),
                },
                Comando::IniciarTurno { id: turno, hilo },
            ],
            T0,
        )
        .unwrap();
    (proyecto, hilo, turno)
}

fn mensaje(hilo: HiloId, turno: TurnoId, rol: Rol, contenido: String) -> Mensaje {
    Mensaje {
        id: MensajeId::nuevo(),
        hilo,
        turno: Some(turno),
        rol,
        contenido,
        creado: T0,
    }
}

/// Agrega `n` mensajes de asistente numerados a partir de `desde`.
fn agregar(almacen: &mut Almacen, hilo: HiloId, turno: TurnoId, desde: usize, n: usize) {
    let eventos = (desde..desde + n)
        .map(|i| Evento::MensajeAgregado {
            mensaje: mensaje(hilo, turno, Rol::Asistente, format!("m{i}")),
        })
        .collect();
    almacen.commit(eventos, T0).unwrap();
}

fn ids(pagina: &PaginaMensajes) -> Vec<MensajeId> {
    pagina.mensajes.iter().map(|m| m.mensaje.id).collect()
}

fn todos_los_ids(almacen: &Almacen, hilo: HiloId) -> Vec<MensajeId> {
    almacen
        .mensajes_de_hilo(hilo)
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect()
}

/// Recorre el hilo de la pagina mas reciente a la mas antigua.
fn recorrer(almacen: &Almacen, hilo: HiloId, limite: usize) -> Vec<PaginaMensajes> {
    let mut paginas = Vec::new();
    let mut cursor = None;
    loop {
        let pagina = almacen.pagina_mensajes(hilo, cursor, limite).unwrap();
        cursor = pagina.anteriores;
        paginas.push(pagina);
        if cursor.is_none() {
            return paginas;
        }
        assert!(paginas.len() < 10_000, "la paginacion no termina");
    }
}

/// Salida de herramienta realista, con texto multibyte, de al menos `bytes`.
fn salida_herramienta(bytes: usize) -> String {
    let mut s = String::new();
    let mut i = 0;
    while s.len() < bytes {
        s.push_str(&format!(
            "   Compiling módulo-ñ-{i} v0.1.0 (C:/proyectos/aether/crates/núcleo)\n"
        ));
        i += 1;
    }
    s
}

// ---------- 1. paginacion por cursor ----------

#[test]
fn pagina_inicial_devuelve_los_mas_recientes_en_orden_cronologico() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo, turno) = crear_hilo(&mut almacen, None);
    agregar(&mut almacen, hilo, turno, 0, 120);
    let todos = todos_los_ids(&almacen, hilo);

    let pagina = almacen.pagina_mensajes(hilo, None, 50).unwrap();

    assert_eq!(ids(&pagina), todos[70..].to_vec());
    assert_eq!(pagina.mensajes[0].mensaje.contenido, "m70");
    assert_eq!(pagina.mensajes[49].mensaje.contenido, "m119");
    assert!(pagina.anteriores.is_some());
}

#[test]
fn cargar_mas_antiguos_recorre_todo_sin_huecos_ni_repetidos() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo, turno) = crear_hilo(&mut almacen, None);
    agregar(&mut almacen, hilo, turno, 0, 120);
    let todos = todos_los_ids(&almacen, hilo);

    let paginas = recorrer(&almacen, hilo, 50);

    let tamanos: Vec<usize> = paginas.iter().map(|p| p.mensajes.len()).collect();
    assert_eq!(tamanos, vec![50, 50, 20]);
    let mut reconstruido = Vec::new();
    for pagina in paginas.iter().rev() {
        reconstruido.extend(ids(pagina));
    }
    assert_eq!(reconstruido, todos);
}

#[test]
fn ultima_pagina_exacta_no_devuelve_cursor() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo, turno) = crear_hilo(&mut almacen, None);
    agregar(&mut almacen, hilo, turno, 0, 100);

    let paginas = recorrer(&almacen, hilo, 50);

    assert_eq!(paginas.len(), 2);
    assert!(paginas[1].anteriores.is_none());
    assert_eq!(paginas[1].mensajes.len(), 50);
}

#[test]
fn limite_se_acota_entre_uno_y_el_maximo() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo, turno) = crear_hilo(&mut almacen, None);
    agregar(&mut almacen, hilo, turno, 0, MAX_PAGINA_MENSAJES + 10);

    let minima = almacen.pagina_mensajes(hilo, None, 0).unwrap();
    assert_eq!(minima.mensajes.len(), 1);
    assert!(minima.anteriores.is_some());

    let maxima = almacen
        .pagina_mensajes(hilo, None, MAX_PAGINA_MENSAJES + 1000)
        .unwrap();
    assert_eq!(maxima.mensajes.len(), MAX_PAGINA_MENSAJES);
    assert!(maxima.anteriores.is_some());

    let resto = almacen
        .pagina_mensajes(hilo, maxima.anteriores, usize::MAX)
        .unwrap();
    assert_eq!(resto.mensajes.len(), 10);
    assert!(resto.anteriores.is_none());
}

#[test]
fn mensajes_nuevos_no_desplazan_el_cursor() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo, turno) = crear_hilo(&mut almacen, None);
    agregar(&mut almacen, hilo, turno, 0, 30);
    let todos = todos_los_ids(&almacen, hilo);

    let primera = almacen.pagina_mensajes(hilo, None, 10).unwrap();
    agregar(&mut almacen, hilo, turno, 30, 15);
    let segunda = almacen
        .pagina_mensajes(hilo, primera.anteriores, 10)
        .unwrap();

    assert_eq!(ids(&primera), todos[20..30].to_vec());
    assert_eq!(ids(&segunda), todos[10..20].to_vec());
}

#[test]
fn hilo_vacio_o_inexistente_da_pagina_vacia() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo, _) = crear_hilo(&mut almacen, None);

    for h in [hilo, HiloId::nuevo()] {
        let pagina = almacen.pagina_mensajes(h, None, 50).unwrap();
        assert!(pagina.mensajes.is_empty());
        assert!(pagina.anteriores.is_none());
    }
}

#[test]
fn pagina_no_mezcla_mensajes_de_otros_hilos() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (proyecto, a, ta) = crear_hilo(&mut almacen, None);
    let (_, b, tb) = crear_hilo(&mut almacen, Some(proyecto));
    for i in 0..20 {
        agregar(&mut almacen, a, ta, i, 1);
        agregar(&mut almacen, b, tb, 100 + i, 1);
    }

    let paginas = recorrer(&almacen, a, 7);

    let vistos: Vec<MensajeId> = paginas.iter().rev().flat_map(ids).collect();
    assert_eq!(vistos, todos_los_ids(&almacen, a));
    assert!(
        paginas
            .iter()
            .flat_map(|p| &p.mensajes)
            .all(|m| m.mensaje.hilo == a)
    );
}

// ---------- 2. salida de herramientas bajo demanda ----------

fn hilo_con_salidas(almacen: &mut Almacen) -> (HiloId, Vec<Mensaje>) {
    let (_, hilo, turno) = crear_hilo(almacen, None);
    let mensajes = vec![
        mensaje(hilo, turno, Rol::Asistente, "voy a compilar".into()),
        mensaje(hilo, turno, Rol::Herramienta, salida_herramienta(20_000)),
        mensaje(hilo, turno, Rol::Herramienta, "ok".into()),
        mensaje(hilo, turno, Rol::Asistente, salida_herramienta(20_000)),
    ];
    let eventos = mensajes
        .iter()
        .cloned()
        .map(|mensaje| Evento::MensajeAgregado { mensaje })
        .collect();
    almacen.commit(eventos, T0).unwrap();
    (hilo, mensajes)
}

fn assert_resumen(item: &MensajeHistorial, original: &Mensaje) {
    assert_eq!(item.mensaje.id, original.id);
    assert!(!item.completo, "la salida grande debe venir resumida");
    assert!(item.mensaje.contenido.len() <= MAX_RESUMEN_HERRAMIENTA);
    assert!(!item.mensaje.contenido.is_empty());
    assert!(original.contenido.starts_with(&item.mensaje.contenido));
    assert_eq!(item.bytes_contenido, original.contenido.len() as u64);
}

#[test]
fn salida_de_herramienta_grande_se_omite_en_la_pagina_y_se_lee_bajo_demanda() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (hilo, originales) = hilo_con_salidas(&mut almacen);

    let pagina = almacen.pagina_mensajes(hilo, None, 50).unwrap();

    assert_eq!(pagina.mensajes.len(), 4);
    assert_resumen(&pagina.mensajes[1], &originales[1]);
    assert_eq!(
        almacen.contenido_mensaje(originales[1].id).unwrap(),
        Some(originales[1].contenido.clone())
    );
}

#[test]
fn salida_pequena_y_mensajes_de_otros_roles_van_completos() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (hilo, originales) = hilo_con_salidas(&mut almacen);

    let pagina = almacen.pagina_mensajes(hilo, None, 50).unwrap();

    for i in [0, 2, 3] {
        let item = &pagina.mensajes[i];
        assert!(item.completo, "mensaje {i} debe venir completo");
        assert_eq!(item.mensaje, originales[i]);
        assert_eq!(item.bytes_contenido, originales[i].contenido.len() as u64);
        assert_eq!(
            almacen.contenido_mensaje(originales[i].id).unwrap(),
            Some(originales[i].contenido.clone())
        );
    }
}

#[test]
fn api_vieja_y_log_de_eventos_conservan_el_contenido_completo() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (hilo, originales) = hilo_con_salidas(&mut almacen);

    assert_eq!(almacen.mensajes_de_hilo(hilo).unwrap(), originales);
    let del_log: Vec<Mensaje> = almacen
        .eventos_desde(0)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.evento {
            Evento::MensajeAgregado { mensaje } => Some(mensaje),
            _ => None,
        })
        .collect();
    assert_eq!(del_log, originales);
}

#[test]
fn contenido_de_mensaje_inexistente_es_none() {
    let almacen = Almacen::en_memoria().unwrap();
    assert_eq!(almacen.contenido_mensaje(MensajeId::nuevo()).unwrap(), None);
}

/// Mayor contenido de herramienta guardado en la tabla `mensajes`, en bytes.
fn mayor_salida_en_mensajes(ruta: &Path) -> i64 {
    let conn = rusqlite::Connection::open(ruta).unwrap();
    conn.query_row(
        "SELECT COALESCE(MAX(length(CAST(contenido AS BLOB))), 0) FROM mensajes
         WHERE rol = 'herramienta'",
        [],
        |f| f.get(0),
    )
    .unwrap()
}

#[test]
fn la_tabla_de_mensajes_solo_guarda_el_resumen_de_las_salidas() {
    let bd = BdTemporal::nueva("resumen");
    let (hilo, originales) = {
        let mut almacen = Almacen::abrir(&bd.0).unwrap();
        hilo_con_salidas(&mut almacen)
    };

    assert!(mayor_salida_en_mensajes(&bd.0) <= MAX_RESUMEN_HERRAMIENTA as i64);
    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.mensajes_de_hilo(hilo).unwrap(), originales);
    assert_eq!(
        almacen.contenido_mensaje(originales[1].id).unwrap(),
        Some(originales[1].contenido.clone())
    );
}

// ---------- 3. indices ----------

/// Consultas por hilo, turno o mensaje que deben resolverse con indice.
const CONSULTAS_CON_INDICE: &[&str] = &[
    "hilos_de_proyecto",
    "mensajes_de_hilo",
    "pagina_mensajes",
    "pagina_mensajes_antes_de",
    "contenido_mensaje",
    "turnos_de_hilo",
    "turno_activo",
    "aprobaciones_de_turno",
    "worktree_de_hilo",
    "checkpoint_de_turno",
    "checkpoints_de_hilo",
    "sesion_de_hilo",
    "cargar_turnos_activos",
    "cargar_aprobaciones_pendientes",
    "cargar_checkpoints_activos",
    "historico_turno",
    "historico_aprobacion",
    "hilo_de_turno",
    "turnos_activos_de_hilo",
];

#[test]
fn consultas_por_hilo_turno_y_mensaje_usan_indice() {
    let bd = BdTemporal::desde_fixture_v4("planes");
    let almacen = Almacen::abrir(&bd.0).unwrap();

    let planes = almacen.planes_de_consulta().unwrap();

    let nombres: BTreeSet<&str> = planes.iter().map(|p| p.nombre).collect();
    for esperado in CONSULTAS_CON_INDICE {
        assert!(nombres.contains(esperado), "falta el plan de {esperado}");
    }
    for plan in &planes {
        assert!(!plan.detalle.is_empty(), "{} sin plan", plan.nombre);
        for linea in &plan.detalle {
            let escaneo_de_tabla = linea.starts_with("SCAN ") && !linea.contains(" USING ");
            assert!(
                !escaneo_de_tabla,
                "{} recorre la tabla completa: {linea}",
                plan.nombre
            );
            assert!(
                !linea.contains("AUTOMATIC"),
                "{} necesita un indice automatico: {linea}",
                plan.nombre
            );
        }
    }
}

/// Indices declarados (sin los automaticos de PRIMARY KEY/UNIQUE en tabla).
fn indices(ruta: &Path) -> Vec<(String, bool)> {
    let conn = rusqlite::Connection::open(ruta).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT name, sql FROM sqlite_master
             WHERE type = 'index' AND sql IS NOT NULL ORDER BY name",
        )
        .unwrap();
    stmt.query_map([], |f| {
        let nombre: String = f.get(0)?;
        let sql: String = f.get(1)?;
        Ok((nombre, sql.trim_start().starts_with("CREATE UNIQUE")))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

#[test]
fn ningun_indice_queda_sin_uso() {
    let bd = BdTemporal::desde_fixture_v4("sin-uso");
    let almacen = Almacen::abrir(&bd.0).unwrap();
    let planes = almacen.planes_de_consulta().unwrap();
    let lineas: Vec<&String> = planes.iter().flat_map(|p| &p.detalle).collect();

    let indices = indices(&bd.0);

    assert!(
        !indices
            .iter()
            .any(|(n, _)| n == "idx_checkpoints_turno_hilo"),
        "idx_checkpoints_turno_hilo duplica el prefijo de idx_checkpoints_turno_referencia"
    );
    // Los UNIQUE se conservan como restriccion aunque ninguna consulta los lea.
    for (nombre, _) in indices.iter().filter(|(_, unico)| !unico) {
        assert!(
            lineas.iter().any(|l| l.contains(nombre.as_str())),
            "ninguna consulta usa {nombre}"
        );
    }
}

// ---------- 4. migracion v4 -> v5 ----------

/// Contenido de la salida grande guardada en la fixture v4.
fn salida_grande_fixture() -> String {
    (0..200)
        .map(|i| format!("línea ñ de salida {i}\n"))
        .collect()
}

fn contar_eventos(ruta: &Path) -> i64 {
    let conn = rusqlite::Connection::open(ruta).unwrap();
    conn.query_row("SELECT COUNT(*) FROM eventos", [], |f| f.get(0))
        .unwrap()
}

#[test]
fn bd_v4_real_migra_a_v5_sin_perder_datos() {
    let bd = BdTemporal::desde_fixture_v4("migracion-v5");
    let eventos_antes = contar_eventos(&bd.0);

    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), VERSION_ACTUAL);

    let proyectos = almacen.listar_proyectos().unwrap();
    assert_eq!(proyectos.len(), 1);
    assert_eq!(proyectos[0].nombre, "fixture");
    let hilos = almacen.hilos_de_proyecto(proyectos[0].id).unwrap();
    assert_eq!(hilos.len(), 1);
    let hilo = hilos[0].id;

    let mensajes = almacen.mensajes_de_hilo(hilo).unwrap();
    let contenidos: Vec<&str> = mensajes.iter().map(|m| m.contenido.as_str()).collect();
    let grande = salida_grande_fixture();
    assert_eq!(
        contenidos,
        vec!["hola", "respuesta corta", grande.as_str(), "ok", "sigue"]
    );
    assert_eq!(mensajes[2].rol, Rol::Herramienta);

    let pagina = almacen.pagina_mensajes(hilo, None, 50).unwrap();
    assert_eq!(pagina.mensajes.len(), 5);
    assert_resumen(&pagina.mensajes[2], &mensajes[2]);
    assert!(pagina.mensajes[3].completo);
    assert_eq!(
        almacen.contenido_mensaje(mensajes[2].id).unwrap(),
        Some(grande.clone())
    );

    assert_eq!(almacen.turnos_de_hilo(hilo).unwrap().len(), 2);
    assert_eq!(almacen.checkpoints_de_hilo(hilo).unwrap().len(), 1);
    let tamano = almacen.tamano_estado();
    assert_eq!((tamano.turnos, tamano.aprobaciones), (1, 1));
    assert_eq!(
        almacen.eventos_desde(0).unwrap().len() as i64,
        eventos_antes
    );
    drop(almacen);

    assert!(mayor_salida_en_mensajes(&bd.0) <= MAX_RESUMEN_HERRAMIENTA as i64);
    assert_eq!(contar_eventos(&bd.0), eventos_antes);

    // Reabrir no vuelve a migrar ni cambia nada.
    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), VERSION_ACTUAL);
    assert_eq!(almacen.mensajes_de_hilo(hilo).unwrap(), mensajes);
}

#[test]
fn fixture_v4_sigue_en_esquema_v4() {
    let bd = BdTemporal::desde_fixture_v4("fixture");
    let conn = rusqlite::Connection::open(&bd.0).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |f| f.get(0))
        .unwrap();
    assert_eq!(version, 4);
}

#[test]
fn migracion_v5_procesa_mas_de_un_lote_de_salidas_grandes() {
    const EXTRAS: usize = 300;
    let bd = BdTemporal::desde_fixture_v4("migracion-v5-lotes");
    let mut esperados = Vec::with_capacity(EXTRAS);
    {
        let mut conn = rusqlite::Connection::open(&bd.0).unwrap();
        let hilo: String = conn
            .query_row("SELECT id FROM hilos LIMIT 1", [], |f| f.get(0))
            .unwrap();
        let turno: String = conn
            .query_row("SELECT id FROM turnos LIMIT 1", [], |f| f.get(0))
            .unwrap();
        let tx = conn.transaction().unwrap();
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO mensajes (id, hilo, turno, rol, contenido, creado)
                     VALUES (?1, ?2, ?3, 'herramienta', ?4, ?5)",
                )
                .unwrap();
            for i in 0..EXTRAS {
                let id = MensajeId::nuevo();
                let cuerpo = format!("salida-{i:03}-{}", "x".repeat(MAX_RESUMEN_HERRAMIENTA + 64));
                stmt.execute(rusqlite::params![
                    id.to_string(),
                    &hilo,
                    &turno,
                    &cuerpo,
                    T0.0
                ])
                .unwrap();
                esperados.push((id, cuerpo));
            }
        }
        tx.commit().unwrap();
    }

    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), VERSION_ACTUAL);
    for (id, cuerpo) in &esperados {
        assert_eq!(
            almacen.contenido_mensaje(*id).unwrap().as_deref(),
            Some(cuerpo.as_str())
        );
    }
    drop(almacen);

    assert!(mayor_salida_en_mensajes(&bd.0) <= MAX_RESUMEN_HERRAMIENTA as i64);
    let conn = rusqlite::Connection::open(&bd.0).unwrap();
    let total_salidas: i64 = conn
        .query_row("SELECT COUNT(*) FROM salidas_herramienta", [], |f| f.get(0))
        .unwrap();
    assert_eq!(total_salidas, (EXTRAS + 1) as i64);
}
