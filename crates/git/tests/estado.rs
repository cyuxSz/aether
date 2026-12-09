//! Tests de `Repo::estado`: consulta de solo lectura que no reescribe el índice del usuario.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use aether_git::{EntradaEstado, Repo, argumentos_estado, parsear_estado};
use tempfile::TempDir;

const VARIABLES_GIT: [&str; 14] = [
    "GIT_DIR",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_OPTIONAL_LOCKS",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
];

fn git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    for v in VARIABLES_GIT {
        cmd.env_remove(v);
    }
    let salida = cmd
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git en PATH");
    assert!(
        salida.status.success(),
        "git {args:?} falló: {}",
        String::from_utf8_lossy(&salida.stderr)
    );
    String::from_utf8_lossy(&salida.stdout)
        .trim_end()
        .to_string()
}

fn repo_temporal() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let raiz = tmp.path().join("repo");
    fs::create_dir(&raiz).unwrap();
    git(&raiz, &["init", "-q", "--initial-branch=main"]);
    for (k, v) in [
        ("user.name", "Prueba"),
        ("user.email", "prueba@example.com"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git(&raiz, &["config", k, v]);
    }
    fs::write(raiz.join("a.txt"), "uno").unwrap();
    fs::write(raiz.join("b.txt"), "dos").unwrap();
    git(&raiz, &["add", "-A"]);
    git(&raiz, &["commit", "-q", "-m", "inicial"]);
    (tmp, raiz)
}

/// Cambia la fecha de modificación sin tocar el contenido: el índice queda con datos de
/// `stat` viejos y un `git status` normal lo reescribiría al refrescarlo.
fn envejecer(ruta: &Path) {
    let viejo = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::OpenOptions::new()
        .write(true)
        .open(ruta)
        .unwrap()
        .set_modified(viejo)
        .unwrap();
}

fn entrada(indice: char, arbol: char, ruta: &str) -> EntradaEstado {
    EntradaEstado {
        indice,
        arbol,
        ruta: PathBuf::from(ruta),
        origen: None,
    }
}

// ---------- puros ----------

#[test]
fn argumentos_desactivan_los_bloqueos_opcionales() {
    let a = argumentos_estado();
    assert_eq!(
        a.first().map(|s| s.to_str().unwrap()),
        Some("--no-optional-locks")
    );
    let pos_status = a
        .iter()
        .position(|s| s == "status")
        .expect("subcomando status");
    assert!(pos_status > 0, "la opción global va antes del subcomando");
    for esperado in ["--porcelain=v1", "-z", "--untracked-files=all"] {
        assert!(a.iter().any(|s| s == esperado), "falta {esperado}: {a:?}");
    }
}

#[test]
fn parsea_porcelain_z_con_renombres() {
    let crudo = b" M a.txt\0?? nuevo dir/c.txt\0R  destino.txt\0origen.txt\0A  d.txt\0";
    let entradas = parsear_estado(crudo).unwrap();
    assert_eq!(
        entradas,
        vec![
            entrada(' ', 'M', "a.txt"),
            entrada('?', '?', "nuevo dir/c.txt"),
            EntradaEstado {
                indice: 'R',
                arbol: ' ',
                ruta: PathBuf::from("destino.txt"),
                origen: Some(PathBuf::from("origen.txt")),
            },
            entrada('A', ' ', "d.txt"),
        ]
    );
}

#[test]
fn parsea_salida_vacia() {
    assert_eq!(parsear_estado(b"").unwrap(), Vec::<EntradaEstado>::new());
}

#[test]
fn rechaza_salida_malformada() {
    assert!(parsear_estado(b"M\0").is_err());
    assert!(parsear_estado(b"R  sin-origen.txt\0").is_err());
}

// ---------- contra un repo real ----------

#[test]
fn estado_lista_cambios_y_no_seguidos() {
    let (_tmp, raiz) = repo_temporal();
    fs::write(raiz.join("a.txt"), "cambiado").unwrap();
    fs::write(raiz.join("nuevo.txt"), "x").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let mut entradas = repo.estado().unwrap();
    entradas.sort_by(|x, y| x.ruta.cmp(&y.ruta));
    assert_eq!(
        entradas,
        vec![entrada(' ', 'M', "a.txt"), entrada('?', '?', "nuevo.txt")]
    );
}

#[test]
fn estado_no_reescribe_el_indice_del_usuario() {
    let (_tmp, raiz) = repo_temporal();
    let indice = raiz.join(".git").join("index");
    envejecer(&raiz.join("a.txt"));
    let antes = fs::read(&indice).unwrap();

    let repo = Repo::abrir(&raiz).unwrap();
    assert_eq!(repo.estado().unwrap(), Vec::<EntradaEstado>::new());
    assert_eq!(fs::read(&indice).unwrap(), antes, "el índice cambió");
    assert!(!raiz.join(".git").join("index.lock").exists());

    // Control: un `git status` normal sí refresca y reescribe el índice en este escenario.
    git(&raiz, &["status", "--porcelain"]);
    assert_ne!(
        fs::read(&indice).unwrap(),
        antes,
        "el escenario no ejercita el refresco del índice"
    );
}
