//! Tests de integración contra repos temporales reales (CLI `git` del sistema, sin red).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use aether_git::{EstadoArchivo, GitError, Repo};
use tempfile::TempDir;

// ---------- utilidades ----------

/// Corre git en `dir`, exige éxito y devuelve stdout sin espacios al final.
fn git(dir: &Path, args: &[&str]) -> String {
    let salida = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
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

/// Repo con rama `main`, identidad local, sin firma ni autocrlf, `.gitignore` con `build/`
/// y un primer commit con `a.txt` = "uno".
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
    fs::write(raiz.join(".gitignore"), "build/\n").unwrap();
    fs::write(raiz.join("a.txt"), "uno").unwrap();
    git(&raiz, &["add", "-A"]);
    git(&raiz, &["commit", "-q", "-m", "inicial"]);
    (tmp, raiz)
}

fn leer(p: &Path) -> String {
    fs::read_to_string(p).unwrap()
}

// ---------- worktrees ----------

#[test]
fn abrir_falla_fuera_de_un_repo() {
    let tmp = TempDir::new().unwrap();
    assert!(Repo::abrir(tmp.path()).is_err());
}

#[test]
fn crear_listar_y_eliminar_worktree() {
    let (tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    let ruta = tmp.path().join("wt-uno");

    let wt = repo.crear_worktree("hilo/uno", "main", &ruta).unwrap();
    assert_eq!(wt.rama.as_deref(), Some("hilo/uno"));
    assert!(ruta.join("a.txt").exists());
    assert_eq!(
        git(&ruta, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "hilo/uno"
    );
    assert_eq!(
        git(&ruta, &["rev-parse", "HEAD"]),
        git(&raiz, &["rev-parse", "main"])
    );

    let lista = repo.listar_worktrees().unwrap();
    assert_eq!(lista.len(), 2, "principal + hilo: {lista:#?}");
    let del_hilo = lista
        .iter()
        .find(|w| w.rama.as_deref() == Some("hilo/uno"))
        .expect("worktree del hilo listado");
    assert_eq!(del_hilo.ruta.file_name().unwrap(), "wt-uno");
    assert_eq!(
        del_hilo.head.as_deref(),
        Some(git(&raiz, &["rev-parse", "main"]).as_str())
    );
    assert!(lista.iter().any(|w| w.rama.as_deref() == Some("main")));

    repo.eliminar_worktree(&ruta, false).unwrap();
    assert!(!ruta.exists());
    assert_eq!(repo.listar_worktrees().unwrap().len(), 1);
}

#[test]
fn eliminar_worktree_sucio_requiere_forzar() {
    let (tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    let ruta = tmp.path().join("wt-sucio");
    repo.crear_worktree("hilo/sucio", "main", &ruta).unwrap();
    fs::write(ruta.join("a.txt"), "cambiado").unwrap();

    match repo.eliminar_worktree(&ruta, false) {
        Err(GitError::Comando { stderr, .. }) => assert!(!stderr.trim().is_empty()),
        otro => panic!("sin forzar debería fallar con Comando, fue {otro:?}"),
    }
    assert!(ruta.exists());

    repo.eliminar_worktree(&ruta, true).unwrap();
    assert!(!ruta.exists());
}

#[test]
fn crear_worktree_rechaza_argumentos_con_guion() {
    let (tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    let ruta = tmp.path().join("wt-x");

    for (rama, base) in [
        ("--force", "main"),
        ("hilo/x", "--orphan"),
        ("a..b", "main"),
    ] {
        assert!(
            matches!(
                repo.crear_worktree(rama, base, &ruta),
                Err(GitError::ArgumentoInvalido(_))
            ),
            "rama={rama:?} base={base:?}"
        );
    }
    assert!(matches!(
        repo.crear_worktree("hilo/x", "main", Path::new("-ruta")),
        Err(GitError::ArgumentoInvalido(_))
    ));
    assert!(!ruta.exists());
    assert_eq!(repo.listar_worktrees().unwrap().len(), 1);
}

// ---------- errores con stderr ----------

#[test]
fn error_de_git_incluye_stderr() {
    let (tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    let err = repo
        .eliminar_worktree(&tmp.path().join("no-existe"), false)
        .unwrap_err();
    match &err {
        GitError::Comando { stderr, .. } => {
            let s = stderr.trim();
            assert!(!s.is_empty());
            assert!(err.to_string().contains(s), "Display sin stderr: {err}");
        }
        otro => panic!("esperaba Comando, fue {otro:?}"),
    }
}

// ---------- diff del worktree contra una base ----------

#[test]
fn diff_incluye_sin_seguimiento_respeta_gitignore_y_no_toca_el_indice() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();

    fs::write(raiz.join("a.txt"), "dos").unwrap();
    fs::write(raiz.join("nuevo.txt"), "hola\n").unwrap();
    fs::create_dir(raiz.join("build")).unwrap();
    fs::write(raiz.join("build").join("x.log"), "ignorado").unwrap();
    let estado_antes = git(&raiz, &["status", "--porcelain"]);

    let archivos = repo.diff("main").unwrap();
    let mut rutas: Vec<&str> = archivos.iter().map(|a| a.ruta.as_str()).collect();
    rutas.sort();
    assert_eq!(rutas, ["a.txt", "nuevo.txt"]);

    let a = archivos.iter().find(|a| a.ruta == "a.txt").unwrap();
    assert_eq!(a.estado, EstadoArchivo::Modificado);
    assert_eq!((a.anadidas, a.borradas), (1, 1));
    let n = archivos.iter().find(|a| a.ruta == "nuevo.txt").unwrap();
    assert_eq!(n.estado, EstadoArchivo::Anadido);
    assert_eq!((n.anadidas, n.borradas), (1, 0));

    // El índice del usuario no cambió: nuevo.txt sigue sin seguimiento.
    assert_eq!(git(&raiz, &["status", "--porcelain"]), estado_antes);
    assert_eq!(git(&raiz, &["diff", "--cached", "--name-only"]), "");
}

#[test]
fn diff_rechaza_base_con_guion() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    assert!(matches!(
        repo.diff("--output=x"),
        Err(GitError::ArgumentoInvalido(_))
    ));
}

// ---------- checkpoints con refs ocultas ----------

#[test]
fn checkpoint_guarda_ref_oculta_sin_tocar_indice_ni_rama() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();

    fs::write(raiz.join("a.txt"), "dos").unwrap();
    fs::write(raiz.join("nuevo.txt"), "n").unwrap();
    fs::create_dir(raiz.join("build")).unwrap();
    fs::write(raiz.join("build").join("x.log"), "ignorado").unwrap();

    let head_antes = git(&raiz, &["rev-parse", "HEAD"]);
    let estado_antes = git(&raiz, &["status", "--porcelain"]);

    let cp = repo.guardar_checkpoint("h1").unwrap();
    assert_eq!(cp.hilo, "h1");
    assert_eq!(cp.numero, 1);
    assert_eq!(cp.referencia, "refs/aether/checkpoints/h1/1");
    assert_eq!(git(&raiz, &["rev-parse", &cp.referencia]), cp.commit);

    // Contenido de la instantánea: incluye sin seguimiento, excluye ignorados.
    let arbol = git(&raiz, &["ls-tree", "-r", "--name-only", &cp.commit]);
    let mut nombres: Vec<&str> = arbol.lines().collect();
    nombres.sort();
    assert_eq!(nombres, [".gitignore", "a.txt", "nuevo.txt"]);
    assert_eq!(
        git(&raiz, &["show", &format!("{}:a.txt", cp.commit)]),
        "dos"
    );

    // Nada cambió para el usuario.
    assert_eq!(git(&raiz, &["rev-parse", "HEAD"]), head_antes);
    assert_eq!(git(&raiz, &["rev-parse", "refs/heads/main"]), head_antes);
    assert_eq!(git(&raiz, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(git(&raiz, &["status", "--porcelain"]), estado_antes);
    assert_eq!(git(&raiz, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(
        git(
            &raiz,
            &["for-each-ref", "--format=%(refname)", "refs/heads"]
        ),
        "refs/heads/main"
    );
}

#[test]
fn checkpoints_se_numeran_y_listan_en_orden_numerico_por_hilo() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();

    let c1 = repo.guardar_checkpoint("h").unwrap();
    fs::write(raiz.join("a.txt"), "dos").unwrap();
    let c2 = repo.guardar_checkpoint("h").unwrap();
    assert_eq!((c1.numero, c2.numero), (1, 2));

    // Un ref 10 puesto a mano: el siguiente es 11 y el orden es numérico, no lexicográfico.
    git(
        &raiz,
        &["update-ref", "refs/aether/checkpoints/h/10", &c2.commit],
    );
    let c11 = repo.guardar_checkpoint("h").unwrap();
    assert_eq!(c11.numero, 11);

    // Otro hilo con prefijo parecido no se mezcla.
    repo.guardar_checkpoint("h2").unwrap();

    let lista = repo.listar_checkpoints("h").unwrap();
    let numeros: Vec<u32> = lista.iter().map(|c| c.numero).collect();
    assert_eq!(numeros, [1, 2, 10, 11]);
    assert!(lista.iter().all(|c| c.hilo == "h"));
    assert_eq!(repo.listar_checkpoints("h2").unwrap().len(), 1);
    assert!(
        repo.listar_checkpoints("sin-checkpoints")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn restaurar_checkpoint_devuelve_el_arbol_de_trabajo() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();

    fs::write(raiz.join("a.txt"), "dos").unwrap();
    fs::write(raiz.join("nuevo.txt"), "n").unwrap();
    fs::create_dir(raiz.join("build")).unwrap();
    fs::write(raiz.join("build").join("x.log"), "ignorado").unwrap();
    let head = git(&raiz, &["rev-parse", "HEAD"]);
    let cp = repo.guardar_checkpoint("h1").unwrap();
    let estado_cp = git(&raiz, &["status", "--porcelain"]);

    // El agente sigue trabajando.
    fs::write(raiz.join("a.txt"), "tres").unwrap();
    fs::remove_file(raiz.join("nuevo.txt")).unwrap();
    fs::write(raiz.join("otro.txt"), "despues").unwrap();
    fs::create_dir(raiz.join("sub")).unwrap();
    fs::write(raiz.join("sub").join("z.txt"), "z").unwrap();

    repo.restaurar_checkpoint(&cp).unwrap();

    assert_eq!(leer(&raiz.join("a.txt")), "dos");
    assert_eq!(leer(&raiz.join("nuevo.txt")), "n");
    assert!(!raiz.join("otro.txt").exists());
    assert!(!raiz.join("sub").join("z.txt").exists());
    assert_eq!(leer(&raiz.join("build").join("x.log")), "ignorado");
    assert_eq!(git(&raiz, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&raiz, &["status", "--porcelain"]), estado_cp);
    assert_eq!(git(&raiz, &["diff", "--cached", "--name-only"]), "");
}

#[test]
fn checkpoint_en_worktree_de_hilo() {
    let (tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    let ruta = tmp.path().join("wt-cp");
    repo.crear_worktree("hilo/cp", "main", &ruta).unwrap();
    let wt = Repo::abrir(&ruta).unwrap();

    fs::write(ruta.join("a.txt"), "en el hilo").unwrap();
    let cp = wt.guardar_checkpoint("hcp").unwrap();
    assert_eq!(
        git(&ruta, &["show", &format!("{}:a.txt", cp.commit)]),
        "en el hilo"
    );
    // La rama del hilo y main no avanzan.
    assert_eq!(
        git(&ruta, &["rev-parse", "HEAD"]),
        git(&raiz, &["rev-parse", "main"])
    );
    assert_eq!(leer(&raiz.join("a.txt")), "uno");
}

#[test]
fn checkpoint_rechaza_hilo_invalido() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    for malo in ["-h", "a/b", "", "a..b"] {
        assert!(matches!(
            repo.guardar_checkpoint(malo),
            Err(GitError::ArgumentoInvalido(_))
        ));
        assert!(matches!(
            repo.listar_checkpoints(malo),
            Err(GitError::ArgumentoInvalido(_))
        ));
    }
}

// ---------- commit y push de la rama del hilo ----------

#[test]
fn commit_y_push_de_la_rama_del_hilo() {
    let (tmp, raiz) = repo_temporal();
    let remoto = tmp.path().join("remoto.git");
    git(
        tmp.path(),
        &["init", "-q", "--bare", remoto.to_str().unwrap()],
    );
    git(
        &raiz,
        &["remote", "add", "origen", remoto.to_str().unwrap()],
    );

    let repo = Repo::abrir(&raiz).unwrap();
    let ruta = tmp.path().join("wt-push");
    repo.crear_worktree("hilo/push", "main", &ruta).unwrap();
    let wt = Repo::abrir(&ruta).unwrap();
    let main_antes = git(&raiz, &["rev-parse", "main"]);

    fs::write(ruta.join("a.txt"), "cambio del hilo").unwrap();
    fs::write(ruta.join("nuevo.txt"), "nuevo").unwrap();
    let sha = wt.commit_todo("-mensaje que empieza con guion").unwrap();

    assert_eq!(git(&ruta, &["rev-parse", "HEAD"]), sha);
    assert_eq!(
        git(&ruta, &["log", "-1", "--format=%s"]),
        "-mensaje que empieza con guion"
    );
    assert_eq!(git(&ruta, &["status", "--porcelain"]), "");
    assert_eq!(git(&raiz, &["rev-parse", "main"]), main_antes);

    wt.push("origen", "hilo/push").unwrap();
    assert_eq!(git(&remoto, &["rev-parse", "refs/heads/hilo/push"]), sha);
    assert_eq!(
        git(
            &ruta,
            &["rev-parse", "--abbrev-ref", "hilo/push@{upstream}"]
        ),
        "origen/hilo/push"
    );
}

#[test]
fn commit_y_push_rechazan_entradas_invalidas() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    fs::write(raiz.join("a.txt"), "x").unwrap();

    assert!(matches!(
        repo.commit_todo("  "),
        Err(GitError::ArgumentoInvalido(_))
    ));
    assert!(matches!(
        repo.push("-x", "main"),
        Err(GitError::ArgumentoInvalido(_))
    ));
    assert!(matches!(
        repo.push("origen", "--all"),
        Err(GitError::ArgumentoInvalido(_))
    ));
    // Nada se commiteó.
    assert_eq!(git(&raiz, &["rev-list", "--count", "HEAD"]), "1");
}

#[test]
fn commit_sin_cambios_es_error() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    assert!(repo.commit_todo("nada").is_err());
    assert_eq!(git(&raiz, &["rev-list", "--count", "HEAD"]), "1");
}

// ---------- Entorno GIT_* heredado ----------

#[test]
fn config_git_heredada_por_entorno_no_tiene_efecto() {
    const MARCA: &str = "AETHER_PRUEBA_HIJO";
    if std::env::var_os(MARCA).is_none() {
        // Re-ejecuta este mismo test con la config inyectada vía GIT_CONFIG_*.
        let salida = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "config_git_heredada_por_entorno_no_tiene_efecto",
                "--nocapture",
            ])
            .env(MARCA, "1")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "user.name")
            .env("GIT_CONFIG_VALUE_0", "Intruso")
            .output()
            .unwrap();
        assert!(
            salida.status.success(),
            "{}{}",
            String::from_utf8_lossy(&salida.stdout),
            String::from_utf8_lossy(&salida.stderr)
        );
        return;
    }
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    fs::write(raiz.join("b.txt"), "x").unwrap();
    repo.commit_todo("con entorno heredado").unwrap();
    let autor = Command::new("git")
        .args(["log", "-1", "--format=%an"])
        .current_dir(&raiz)
        .env_remove("GIT_CONFIG_COUNT")
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&autor.stdout).trim(), "Prueba");
}

#[test]
fn config_git_global_del_usuario_se_conserva() {
    const MARCA: &str = "AETHER_PRUEBA_GLOBAL";
    if std::env::var_os(MARCA).is_none() {
        let tmp = TempDir::new().unwrap();
        let global = tmp.path().join("gitconfig");
        fs::write(
            &global,
            "[user]\n\tname = Global\n\temail = g@example.com\n",
        )
        .unwrap();
        let salida = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "config_git_global_del_usuario_se_conserva",
                "--nocapture",
            ])
            .env(MARCA, "1")
            .env("GIT_CONFIG_GLOBAL", &global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            salida.status.success(),
            "{}{}",
            String::from_utf8_lossy(&salida.stdout),
            String::from_utf8_lossy(&salida.stderr)
        );
        return;
    }
    let tmp = TempDir::new().unwrap();
    let raiz = tmp.path().join("r");
    fs::create_dir(&raiz).unwrap();
    git(&raiz, &["init", "-q", "--initial-branch=main"]);
    fs::write(raiz.join("a.txt"), "x").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    // Sin identidad local: solo la config global (GIT_CONFIG_GLOBAL) la proporciona.
    repo.commit_todo("con config global").unwrap();
    assert_eq!(git(&raiz, &["log", "-1", "--format=%an"]), "Global");
}

#[test]
fn diff_ignora_mnemonic_prefix_de_la_config() {
    let (_tmp, raiz) = repo_temporal();
    git(&raiz, &["config", "diff.mnemonicPrefix", "true"]);
    fs::write(raiz.join("a.txt"), "dos").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].ruta, "a.txt");
    assert_eq!(d[0].estado, EstadoArchivo::Modificado);
}

#[cfg(unix)]
#[test]
fn diff_decodifica_rutas_con_caracteres_especiales() {
    let (_tmp, raiz) = repo_temporal();
    fs::write(raiz.join("ñandú\ty.txt"), "x").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    assert!(d.iter().any(|a| a.ruta == "ñandú\ty.txt"), "{d:?}");
}

#[test]
fn push_rechaza_rama_con_mas_antes_de_ejecutar() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    assert!(matches!(
        repo.push("origen", "+main"),
        Err(GitError::ArgumentoInvalido(_))
    ));
}

#[test]
fn crear_worktree_con_ruta_relativa_se_resuelve_contra_la_raiz() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    let wt = repo
        .crear_worktree("hilo/rel", "main", Path::new("../wt-rel"))
        .unwrap();
    assert_eq!(wt.ruta, repo.raiz().join("../wt-rel"));
    assert!(wt.ruta.join("a.txt").exists());
    assert_eq!(wt.head.unwrap(), git(&raiz, &["rev-parse", "hilo/rel"]));
}

#[test]
fn abrir_conserva_espacios_al_borde_de_la_raiz() {
    let tmp = TempDir::new().unwrap();
    let raiz = tmp.path().join("repo con espacio ");
    if fs::create_dir(&raiz).is_err() || !raiz.exists() {
        return;
    }
    git(&raiz, &["init", "-q"]);
    let repo = Repo::abrir(&raiz).unwrap();
    assert!(repo.raiz().exists(), "{:?}", repo.raiz());
}

#[test]
fn restaurar_con_directorio_sobrante_falla_sin_borrar_nada() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    let cp = repo.guardar_checkpoint("h").unwrap();
    fs::write(raiz.join("nuevo.txt"), "n").unwrap();
    fs::create_dir(raiz.join("vendor")).unwrap();
    git(&raiz.join("vendor"), &["init", "-q"]);
    fs::write(raiz.join("vendor/x"), "x").unwrap();
    assert!(repo.restaurar_checkpoint(&cp).is_err());
    assert!(raiz.join("nuevo.txt").exists());
    assert!(raiz.join("vendor/x").exists());
}

#[test]
fn variables_git_no_permitidas_heredadas_no_tienen_efecto() {
    const MARCA: &str = "AETHER_PRUEBA_LISTA_BLANCA";
    if std::env::var_os(MARCA).is_none() {
        let vacio = TempDir::new().unwrap();
        // Con GIT_EXEC_PATH vacío git no encontraría sus subcomandos; con
        // GIT_LITERAL_PATHSPECS el pathspec `*.txt` dejaría de expandirse.
        let salida = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "variables_git_no_permitidas_heredadas_no_tienen_efecto",
                "--nocapture",
            ])
            .env(MARCA, "1")
            .env("GIT_EXEC_PATH", vacio.path())
            .env("GIT_LITERAL_PATHSPECS", "1")
            .output()
            .unwrap();
        assert!(
            salida.status.success(),
            "{}{}",
            String::from_utf8_lossy(&salida.stdout),
            String::from_utf8_lossy(&salida.stderr)
        );
        return;
    }
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    fs::write(raiz.join("b.txt"), "x").unwrap();
    repo.commit_todo("con variables heredadas").unwrap();
    assert_eq!(
        git(&raiz, &["log", "-1", "--format=%s"]),
        "con variables heredadas"
    );
}
