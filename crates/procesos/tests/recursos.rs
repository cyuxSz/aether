//! Tests de los avisos de recursos del equipo: umbrales con lecturas inyectadas y lectura
//! real del sistema solo donde es barata.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use aether_procesos::{
    AvisoRecursos, FuenteRecursos, Lecturas, NivelRecursos, Recurso, Umbrales, consultar_recursos,
    evaluar, leer_recursos, parsear_loadavg, parsear_meminfo,
};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

fn umbrales() -> Umbrales {
    Umbrales {
        memoria_justa: 2 * GIB,
        memoria_critica: 512 * MIB,
        disco_justo: 5 * GIB,
        disco_critico: GIB,
        carga_justa: 1.0,
        carga_critica: 2.0,
    }
}

fn holgadas() -> Lecturas {
    Lecturas {
        memoria_libre: Some(16 * GIB),
        disco_libre: Some(200 * GIB),
        carga: Some(0.2),
    }
}

// ---------- umbrales ----------

#[test]
fn umbrales_por_defecto_son_coherentes() {
    let u = Umbrales::default();
    assert!(u.memoria_critica > 0 && u.memoria_critica < u.memoria_justa);
    assert!(u.disco_critico > 0 && u.disco_critico < u.disco_justo);
    assert!(u.carga_justa > 0.0 && u.carga_justa < u.carga_critica);
}

#[test]
fn todo_holgado_es_ok_sin_motivo() {
    let aviso = evaluar(&holgadas(), &umbrales());
    assert_eq!(
        aviso,
        AvisoRecursos {
            nivel: NivelRecursos::Ok,
            recurso: None,
            motivo: String::new(),
        }
    );
}

#[test]
fn sin_lecturas_es_ok() {
    let vacias = Lecturas {
        memoria_libre: None,
        disco_libre: None,
        carga: None,
    };
    let aviso = evaluar(&vacias, &umbrales());
    assert_eq!(aviso.nivel, NivelRecursos::Ok);
    assert_eq!(aviso.recurso, None);
}

#[test]
fn memoria_en_el_umbral_justo_avisa_justo() {
    let l = Lecturas {
        memoria_libre: Some(2 * GIB),
        ..holgadas()
    };
    let aviso = evaluar(&l, &umbrales());
    assert_eq!(aviso.nivel, NivelRecursos::Justo);
    assert_eq!(aviso.recurso, Some(Recurso::Memoria));
    assert!(aviso.motivo.contains("memoria"), "{}", aviso.motivo);
}

#[test]
fn memoria_por_encima_del_umbral_justo_es_ok() {
    let l = Lecturas {
        memoria_libre: Some(2 * GIB + 1),
        ..holgadas()
    };
    assert_eq!(evaluar(&l, &umbrales()).nivel, NivelRecursos::Ok);
}

#[test]
fn memoria_en_el_umbral_critico_avisa_critico() {
    let l = Lecturas {
        memoria_libre: Some(512 * MIB),
        ..holgadas()
    };
    let aviso = evaluar(&l, &umbrales());
    assert_eq!(aviso.nivel, NivelRecursos::Critico);
    assert_eq!(aviso.recurso, Some(Recurso::Memoria));
}

#[test]
fn disco_justo_y_critico() {
    let justo = Lecturas {
        disco_libre: Some(3 * GIB),
        ..holgadas()
    };
    let aviso = evaluar(&justo, &umbrales());
    assert_eq!(aviso.nivel, NivelRecursos::Justo);
    assert_eq!(aviso.recurso, Some(Recurso::Disco));
    assert!(aviso.motivo.contains("disco"), "{}", aviso.motivo);

    let critico = Lecturas {
        disco_libre: Some(100 * MIB),
        ..holgadas()
    };
    let aviso = evaluar(&critico, &umbrales());
    assert_eq!(aviso.nivel, NivelRecursos::Critico);
    assert_eq!(aviso.recurso, Some(Recurso::Disco));
}

#[test]
fn carga_justa_y_critica() {
    let justa = Lecturas {
        carga: Some(1.0),
        ..holgadas()
    };
    let aviso = evaluar(&justa, &umbrales());
    assert_eq!(aviso.nivel, NivelRecursos::Justo);
    assert_eq!(aviso.recurso, Some(Recurso::Carga));
    assert!(aviso.motivo.contains("carga"), "{}", aviso.motivo);

    let critica = Lecturas {
        carga: Some(2.5),
        ..holgadas()
    };
    assert_eq!(evaluar(&critica, &umbrales()).nivel, NivelRecursos::Critico);
}

#[test]
fn gana_el_recurso_peor() {
    // Memoria justa y disco crítico: manda el disco.
    let l = Lecturas {
        memoria_libre: Some(GIB),
        disco_libre: Some(100 * MIB),
        carga: Some(0.1),
    };
    let aviso = evaluar(&l, &umbrales());
    assert_eq!(aviso.nivel, NivelRecursos::Critico);
    assert_eq!(aviso.recurso, Some(Recurso::Disco));
}

#[test]
fn a_igual_nivel_manda_memoria_luego_disco_luego_carga() {
    let todos_justos = Lecturas {
        memoria_libre: Some(GIB),
        disco_libre: Some(3 * GIB),
        carga: Some(1.5),
    };
    assert_eq!(
        evaluar(&todos_justos, &umbrales()).recurso,
        Some(Recurso::Memoria)
    );
    let disco_y_carga = Lecturas {
        memoria_libre: Some(16 * GIB),
        ..todos_justos
    };
    assert_eq!(
        evaluar(&disco_y_carga, &umbrales()).recurso,
        Some(Recurso::Disco)
    );
}

#[test]
fn carga_no_finita_se_ignora() {
    for raro in [f64::NAN, f64::INFINITY, -1.0] {
        let l = Lecturas {
            carga: Some(raro),
            ..holgadas()
        };
        assert_eq!(evaluar(&l, &umbrales()).nivel, NivelRecursos::Ok, "{raro}");
    }
}

#[test]
fn niveles_estan_ordenados() {
    assert!(NivelRecursos::Ok < NivelRecursos::Justo);
    assert!(NivelRecursos::Justo < NivelRecursos::Critico);
}

// ---------- fuente inyectada ----------

struct Falsa {
    rutas: RefCell<Vec<PathBuf>>,
}

impl FuenteRecursos for Falsa {
    fn memoria_libre(&self) -> Option<u64> {
        Some(7 * GIB)
    }
    fn disco_libre(&self, ruta: &Path) -> Option<u64> {
        self.rutas.borrow_mut().push(ruta.to_path_buf());
        Some(9 * GIB)
    }
    fn carga(&self) -> Option<f64> {
        None
    }
}

#[test]
fn leer_recursos_consulta_la_fuente_con_la_ruta_del_proyecto() {
    let f = Falsa {
        rutas: RefCell::new(Vec::new()),
    };
    let l = leer_recursos(&f, Path::new("proyecto"));
    assert_eq!(
        l,
        Lecturas {
            memoria_libre: Some(7 * GIB),
            disco_libre: Some(9 * GIB),
            carga: None,
        }
    );
    assert_eq!(*f.rutas.borrow(), vec![PathBuf::from("proyecto")]);
}

// ---------- parsers de /proc ----------

#[test]
fn meminfo_usa_mem_available_en_bytes() {
    let texto = "MemTotal:       16303428 kB\nMemFree:         1234567 kB\nMemAvailable:    8000000 kB\nBuffers:          100 kB\n";
    assert_eq!(parsear_meminfo(texto), Some(8_000_000 * 1024));
}

#[test]
fn meminfo_sin_mem_available_o_malformado_es_none() {
    assert_eq!(parsear_meminfo("MemTotal: 100 kB\nMemFree: 50 kB\n"), None);
    assert_eq!(parsear_meminfo("MemAvailable: muchos kB\n"), None);
    assert_eq!(parsear_meminfo(""), None);
}

#[test]
fn loadavg_se_normaliza_por_nucleo() {
    let carga = parsear_loadavg("4.00 3.00 2.00 1/123 4567\n", 8).unwrap();
    assert!((carga - 0.5).abs() < 1e-9, "{carga}");
}

#[test]
fn loadavg_malformado_o_sin_nucleos_es_none() {
    assert_eq!(parsear_loadavg("", 4), None);
    assert_eq!(parsear_loadavg("x 1 1", 4), None);
    assert_eq!(parsear_loadavg("1.0 1.0 1.0 1/1 1", 0), None);
}

// ---------- sistema real ----------

#[test]
fn consultar_recursos_con_umbrales_nulos_es_ok() {
    let tmp = tempfile::tempdir().unwrap();
    let nulos = Umbrales {
        memoria_justa: 0,
        memoria_critica: 0,
        disco_justo: 0,
        disco_critico: 0,
        carga_justa: f64::INFINITY,
        carga_critica: f64::INFINITY,
    };
    let aviso = consultar_recursos(tmp.path(), &nulos);
    assert_eq!(aviso.nivel, NivelRecursos::Ok, "{aviso:?}");
}

#[cfg(unix)]
#[test]
fn sistema_lee_el_disco_libre_en_unix() {
    let tmp = tempfile::tempdir().unwrap();
    let l = leer_recursos(&aether_procesos::Sistema, tmp.path());
    assert!(l.disco_libre.is_some_and(|b| b > 0), "{l:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn sistema_lee_memoria_y_carga_en_linux() {
    let tmp = tempfile::tempdir().unwrap();
    let l = leer_recursos(&aether_procesos::Sistema, tmp.path());
    assert!(l.memoria_libre.is_some_and(|b| b > 0), "{l:?}");
    assert!(l.carga.is_some_and(|c| c >= 0.0), "{l:?}");
}
