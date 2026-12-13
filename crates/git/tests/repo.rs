//! Tests de integración contra repos temporales reales (CLI `git` del sistema, sin red).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use aether_git::{EstadoArchivo, GitError, Repo};
use tempfile::TempDir;

// ---------- utilidades ----------

/// Variables que redirigen el repo o fijan la identidad y que un entorno externo podría traer.
const VARIABLES_GIT: [&str; 12] = [
    "GIT_DIR",
    "GIT_CONFIG",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
];

/// Quita de `cmd` las variables de `VARIABLES_GIT` heredadas.
fn sin_variables_git(cmd: &mut Command) -> &mut Command {
    for v in VARIABLES_GIT {
        cmd.env_remove(v);
    }
    cmd
}

/// Comando `git` con el entorno de los fixtures limpio.
fn comando_git() -> Command {
    let mut cmd = Command::new("git");
    sin_variables_git(&mut cmd);
    cmd
}

/// Corre git en `dir`, exige éxito y devuelve stdout sin espacios al final.
fn git(dir: &Path, args: &[&str]) -> String {
    let salida = comando_git()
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
fn esta_ignorada_sigue_gitignore_sin_comodines() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    assert!(repo.esta_ignorada(Path::new("build/salida.bin")).unwrap());
    assert!(!repo.esta_ignorada(Path::new("a.txt")).unwrap());
    assert!(!repo.esta_ignorada(Path::new("nuevo.env")).unwrap());
    // Un comodín no se expande: `*` no coincide con `build/...`.
    assert!(!repo.esta_ignorada(Path::new("*")).unwrap());
    for mala in ["", "../fuera", "./a.txt", ":(glob)build/*"] {
        assert!(
            matches!(
                repo.esta_ignorada(Path::new(mala)),
                Err(GitError::ArgumentoInvalido(_))
            ),
            "{mala}"
        );
    }
    assert!(matches!(
        repo.esta_ignorada(&raiz.join("a.txt")),
        Err(GitError::ArgumentoInvalido(_))
    ));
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
    let mut rutas: Vec<&str> = archivos.iter().map(|a| a.ruta.to_str().unwrap()).collect();
    rutas.sort();
    assert_eq!(rutas, ["a.txt", "nuevo.txt"]);

    let a = archivos
        .iter()
        .find(|a| a.ruta == Path::new("a.txt"))
        .unwrap();
    assert_eq!(a.estado, EstadoArchivo::Modificado);
    assert_eq!((a.anadidas, a.borradas), (1, 1));
    let n = archivos
        .iter()
        .find(|a| a.ruta == Path::new("nuevo.txt"))
        .unwrap();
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
fn restaurar_devuelve_checkpoint_de_seguridad_que_deshace_la_restauracion() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    let cp = repo.guardar_checkpoint("h").unwrap();

    fs::write(raiz.join("a.txt"), "cambiado").unwrap();
    fs::write(raiz.join("nuevo.txt"), "no rastreado").unwrap();

    let seguridad = repo.restaurar_checkpoint(&cp).unwrap();
    assert!(!raiz.join("nuevo.txt").exists());
    assert_ne!(leer(&raiz.join("a.txt")), "cambiado");
    assert_eq!(repo.listar_checkpoints("h").unwrap().len(), 2);
    assert!(seguridad.numero > cp.numero);

    // El contenido del checkpoint de seguridad es el estado previo.
    let contenido = git(&raiz, &["show", &format!("{}:nuevo.txt", seguridad.commit)]);
    assert_eq!(contenido, "no rastreado");

    repo.restaurar_checkpoint(&seguridad).unwrap();
    assert_eq!(leer(&raiz.join("a.txt")), "cambiado");
    assert_eq!(leer(&raiz.join("nuevo.txt")), "no rastreado");
}

#[test]
fn restaurar_rechazada_no_crea_checkpoint_de_seguridad() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    let cp = repo.guardar_checkpoint("h").unwrap();
    fs::create_dir(raiz.join("vendor")).unwrap();
    git(&raiz.join("vendor"), &["init", "-q"]);
    fs::write(raiz.join("vendor/x"), "x").unwrap();
    assert!(matches!(
        repo.restaurar_checkpoint(&cp),
        Err(GitError::Salida(_))
    ));
    assert!(raiz.join("vendor/x").exists());
    assert_eq!(repo.listar_checkpoints("h").unwrap().len(), 1);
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

/// Escribe en `dir` hooks `pre-commit`, `post-commit`, `pre-push` y `post-checkout` que crean
/// un archivo marcador `marca-<hook>` en `marcas`.
fn plantar_hooks(dir: &Path, marcas: &Path) {
    fs::create_dir_all(dir).unwrap();
    let marcas = marcas.to_string_lossy().replace('\\', "/");
    for hook in ["pre-commit", "post-commit", "pre-push", "post-checkout"] {
        let ruta = dir.join(hook);
        let guion = format!("#!/bin/sh\necho x > '{marcas}/marca-{hook}'\n");
        fs::write(&ruta, guion).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&ruta, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

fn marcas_presentes(marcas: &Path) -> Vec<String> {
    fs::read_dir(marcas)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn commit_push_y_worktree_no_ejecutan_hooks_del_repo() {
    let (tmp, raiz) = repo_temporal();
    let marcas = tmp.path().join("marcas");
    fs::create_dir(&marcas).unwrap();
    let remoto = tmp.path().join("remoto.git");
    git(
        tmp.path(),
        &["init", "-q", "--bare", remoto.to_str().unwrap()],
    );
    git(
        &raiz,
        &["remote", "add", "origen", remoto.to_str().unwrap()],
    );
    plantar_hooks(&raiz.join(".git").join("hooks"), &marcas);

    // Control: git sin las protecciones del crate sí ejecuta los hooks plantados.
    fs::write(raiz.join("control.txt"), "x").unwrap();
    git(&raiz, &["add", "-A"]);
    git(&raiz, &["commit", "-q", "-m", "control"]);
    assert!(
        !marcas_presentes(&marcas).is_empty(),
        "el control debía ejecutar hooks"
    );
    for e in fs::read_dir(&marcas).unwrap() {
        fs::remove_file(e.unwrap().path()).unwrap();
    }

    let repo = Repo::abrir(&raiz).unwrap();
    let ruta = tmp.path().join("wt-hooks");
    repo.crear_worktree("hilo/hooks", "main", &ruta).unwrap();
    let wt = Repo::abrir(&ruta).unwrap();
    fs::write(ruta.join("a.txt"), "cambio").unwrap();
    wt.commit_todo("cambio con hooks").unwrap();
    wt.push("origen", "hilo/hooks").unwrap();
    assert_eq!(marcas_presentes(&marcas), Vec::<String>::new());

    // Un `core.hooksPath` configurado en el repo tampoco se usa.
    let propios = tmp.path().join("hooks-propios");
    plantar_hooks(&propios, &marcas);
    git(
        &raiz,
        &["config", "core.hooksPath", propios.to_str().unwrap()],
    );
    let ruta2 = tmp.path().join("wt-hooks-2");
    repo.crear_worktree("hilo/hooks-2", "main", &ruta2).unwrap();
    let wt2 = Repo::abrir(&ruta2).unwrap();
    fs::write(ruta2.join("a.txt"), "otro").unwrap();
    wt2.commit_todo("otro cambio").unwrap();
    wt2.push("origen", "hilo/hooks-2").unwrap();
    assert_eq!(marcas_presentes(&marcas), Vec::<String>::new());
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
        let salida = sin_variables_git(&mut Command::new(std::env::current_exe().unwrap()))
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
    let autor = comando_git()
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
        let salida = sin_variables_git(&mut Command::new(std::env::current_exe().unwrap()))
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
    assert_eq!(d[0].ruta, Path::new("a.txt"));
    assert_eq!(d[0].estado, EstadoArchivo::Modificado);
}

#[cfg(unix)]
#[test]
fn diff_decodifica_rutas_con_caracteres_especiales() {
    let (_tmp, raiz) = repo_temporal();
    fs::write(raiz.join("ñandú\ty.txt"), "x").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    assert!(
        d.iter().any(|a| a.ruta == Path::new("ñandú\ty.txt")),
        "{d:?}"
    );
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
        // GIT_DIR apuntando a un sitio sin repo haría fallar cualquier comando, y
        // GIT_AUTHOR_DATE cambiaría la fecha visible del commit: si el filtro dejara pasar
        // alguna, el test hijo fallaría.
        let salida = sin_variables_git(&mut Command::new(std::env::current_exe().unwrap()))
            .args([
                "--exact",
                "variables_git_no_permitidas_heredadas_no_tienen_efecto",
                "--nocapture",
            ])
            .env(MARCA, "1")
            .env("GIT_DIR", vacio.path())
            .env("GIT_AUTHOR_DATE", "2001-02-03T04:05:06Z")
            .env("GIT_COMMITTER_DATE", "2001-02-03T04:05:06Z")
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
    // El fixture se prepara sin las variables de redirección; el wrapper las recibe en su
    // entorno heredado (las vuelve a poner el proceso padre solo para esta parte).
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    fs::write(raiz.join("b.txt"), "x").unwrap();
    repo.commit_todo("con variables heredadas").unwrap();
    assert_eq!(
        git(&raiz, &["log", "-1", "--format=%s"]),
        "con variables heredadas"
    );
    assert!(
        !git(&raiz, &["log", "-1", "--format=%ad", "--date=short"]).starts_with("2001"),
        "la fecha heredada no debía aplicarse"
    );
}

#[test]
fn diff_no_toca_el_indice_compartido_con_split_index() {
    let (_tmp, raiz) = repo_temporal();
    git(&raiz, &["config", "core.splitIndex", "true"]);
    git(&raiz, &["config", "splitIndex.sharedIndexExpire", "now"]);
    git(&raiz, &["update-index", "--split-index"]);
    fs::write(raiz.join("a.txt"), "dos").unwrap();
    git(&raiz, &["status", "--short"]);
    let compartidos = |raiz: &Path| -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(raiz.join(".git"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("sharedindex."))
            .collect();
        v.sort();
        v
    };
    let antes = compartidos(&raiz);
    assert!(
        !antes.is_empty(),
        "el fixture debía tener índice compartido"
    );
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(compartidos(&raiz), antes);
    assert!(git(&raiz, &["status", "--short"]).contains("a.txt"));
}

#[test]
fn diff_no_escribe_notas_de_textconv_en_el_repo() {
    let (_tmp, raiz) = repo_temporal();
    fs::write(
        raiz.join(".gitattributes"),
        "*.dat diff=cat
",
    )
    .unwrap();
    fs::write(
        raiz.join("x.dat"),
        "uno
",
    )
    .unwrap();
    git(&raiz, &["add", "-A"]);
    git(&raiz, &["commit", "-q", "-m", "dat"]);
    git(&raiz, &["config", "diff.cat.textconv", "cat"]);
    git(&raiz, &["config", "diff.cat.cachetextconv", "true"]);
    fs::write(
        raiz.join("x.dat"),
        "dos
",
    )
    .unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(git(&raiz, &["for-each-ref", "refs/notes"]), "");
}

#[test]
fn restaurar_rechaza_archivo_de_la_instantanea_que_hoy_es_directorio_con_ignorados() {
    let (_tmp, raiz) = repo_temporal();
    fs::write(raiz.join("d"), "archivo").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let cp = repo.guardar_checkpoint("h").unwrap();
    fs::remove_file(raiz.join("d")).unwrap();
    fs::create_dir(raiz.join("d")).unwrap();
    fs::write(raiz.join("d/private"), "secreto").unwrap();
    fs::write(
        raiz.join(".git/info/exclude"),
        "d/private
",
    )
    .unwrap();
    fs::write(raiz.join("nuevo.txt"), "n").unwrap();
    assert!(matches!(
        repo.restaurar_checkpoint(&cp),
        Err(GitError::ArgumentoInvalido(_))
    ));
    assert_eq!(leer(&raiz.join("d/private")), "secreto");
    assert!(raiz.join("nuevo.txt").exists());
}

#[test]
fn restaurar_archivo_que_hoy_es_directorio_con_solo_sobrantes_funciona() {
    let (_tmp, raiz) = repo_temporal();
    fs::write(raiz.join("d"), "archivo").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let cp = repo.guardar_checkpoint("h").unwrap();
    fs::remove_file(raiz.join("d")).unwrap();
    fs::create_dir(raiz.join("d")).unwrap();
    fs::write(raiz.join("d/otro"), "x").unwrap();
    repo.restaurar_checkpoint(&cp).unwrap();
    assert_eq!(leer(&raiz.join("d")), "archivo");
}

#[cfg(unix)]
#[test]
fn diff_funciona_en_un_repo_con_dos_puntos_en_la_ruta() {
    let tmp = TempDir::new().unwrap();
    let raiz = tmp.path().join("proj:v2");
    fs::create_dir(&raiz).unwrap();
    git(&raiz, &["init", "-q", "--initial-branch=main"]);
    for (k, v) in [
        ("user.name", "Prueba"),
        ("user.email", "prueba@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&raiz, &["config", k, v]);
    }
    fs::write(raiz.join("a.txt"), "uno").unwrap();
    git(&raiz, &["add", "-A"]);
    git(&raiz, &["commit", "-q", "-m", "i"]);
    fs::write(raiz.join("a.txt"), "dos").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].ruta, Path::new("a.txt"));
}

// ---------- rutas sin pérdida ----------

#[cfg(unix)]
#[test]
fn abrir_y_listar_conservan_bytes_no_utf8_en_rutas() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let tmp = TempDir::new().unwrap();
    let raiz = tmp.path().join(OsStr::from_bytes(b"repo-\xff"));
    fs::create_dir(&raiz).unwrap();
    git(&raiz, &["init", "-q", "--initial-branch=main"]);
    let repo = Repo::abrir(&raiz).unwrap();
    let esperada = fs::canonicalize(&raiz).unwrap();
    assert_eq!(
        fs::canonicalize(repo.raiz())
            .unwrap()
            .into_os_string()
            .into_vec(),
        esperada.into_os_string().into_vec()
    );
    assert!(repo.raiz().as_os_str().as_bytes().ends_with(b"repo-\xff"));
    let lista = repo.listar_worktrees().unwrap();
    assert!(lista[0].ruta.as_os_str().as_bytes().ends_with(b"repo-\xff"));
}

#[cfg(unix)]
#[test]
fn diff_distingue_rutas_que_difieren_en_bytes_no_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let (_tmp, raiz) = repo_temporal();
    fs::write(raiz.join(OsStr::from_bytes(b"x\xfe")), "1").unwrap();
    fs::write(raiz.join(OsStr::from_bytes(b"x\xff")), "2").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    let mut rutas: Vec<&[u8]> = d.iter().map(|a| a.ruta.as_os_str().as_bytes()).collect();
    rutas.sort();
    assert_eq!(rutas, [&b"x\xfe"[..], &b"x\xff"[..]]);
}

#[test]
fn diff_conserva_rutas_con_espacios_y_no_ascii() {
    let (_tmp, raiz) = repo_temporal();
    fs::write(raiz.join("con espacio.txt"), "x").unwrap();
    fs::write(raiz.join("ñandú.txt"), "x").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    let mut rutas: Vec<&str> = d.iter().map(|a| a.ruta.to_str().unwrap()).collect();
    rutas.sort();
    assert_eq!(rutas, ["con espacio.txt", "ñandú.txt"]);
}

// ---------- marcador de salto de línea final ----------

#[test]
fn diff_distingue_agregar_y_quitar_el_salto_final() {
    use aether_git::LineaDiff;
    let (_tmp, raiz) = repo_temporal();
    fs::write(raiz.join("f.txt"), "hola\n").unwrap();
    git(&raiz, &["add", "f.txt"]);
    git(&raiz, &["commit", "-q", "-m", "con salto"]);
    let repo = Repo::abrir(&raiz).unwrap();

    fs::write(raiz.join("f.txt"), "hola").unwrap();
    let d = repo.diff("HEAD").unwrap();
    assert_eq!(
        d[0].hunks[0].lineas,
        vec![
            LineaDiff::Borrada("hola".into()),
            LineaDiff::Anadida("hola".into()),
            LineaDiff::SinSaltoFinal,
        ]
    );

    fs::write(raiz.join("f.txt"), "hola").unwrap();
    git(&raiz, &["add", "f.txt"]);
    git(&raiz, &["commit", "-q", "-m", "sin salto"]);
    fs::write(raiz.join("f.txt"), "hola\n").unwrap();
    let d = repo.diff("HEAD").unwrap();
    assert_eq!(
        d[0].hunks[0].lineas,
        vec![
            LineaDiff::Borrada("hola".into()),
            LineaDiff::SinSaltoFinal,
            LineaDiff::Anadida("hola".into()),
        ]
    );
}

// ---------- instantánea del diff ----------

#[test]
fn diff_incluye_ignorados_forzados_a_seguimiento_con_el_contenido_del_arbol() {
    let (_tmp, raiz) = repo_temporal();
    fs::create_dir(raiz.join("build")).unwrap();
    fs::write(raiz.join("build").join("forzado.txt"), "v1").unwrap();
    fs::write(raiz.join("build").join("otro.log"), "ignorado").unwrap();
    git(&raiz, &["add", "-f", "build/forzado.txt"]);
    // Lo staged es v1; el árbol de trabajo tiene v2.
    fs::write(raiz.join("build").join("forzado.txt"), "v2").unwrap();
    let estado_antes = git(&raiz, &["status", "--porcelain"]);
    let repo = Repo::abrir(&raiz).unwrap();

    let d = repo.diff("HEAD").unwrap();
    let rutas: Vec<&str> = d.iter().map(|a| a.ruta.to_str().unwrap()).collect();
    assert_eq!(rutas, ["build/forzado.txt"], "{d:?}");
    assert_eq!(d[0].estado, EstadoArchivo::Anadido);
    assert!(
        d[0].hunks[0]
            .lineas
            .contains(&aether_git::LineaDiff::Anadida("v2".into()))
    );
    assert_eq!(git(&raiz, &["status", "--porcelain"]), estado_antes);
}

#[test]
fn diff_muestra_como_borrado_un_forzado_que_ya_no_existe() {
    let (_tmp, raiz) = repo_temporal();
    fs::create_dir(raiz.join("build")).unwrap();
    fs::write(raiz.join("build").join("f.txt"), "x").unwrap();
    git(&raiz, &["add", "-f", "build/f.txt"]);
    git(&raiz, &["commit", "-q", "-m", "con forzado"]);
    fs::remove_file(raiz.join("build").join("f.txt")).unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].estado, EstadoArchivo::Borrado);
}

#[test]
fn diff_con_ruta_del_indice_reemplazada_por_directorio() {
    let (_tmp, raiz) = repo_temporal();
    fs::write(raiz.join("foo"), "a").unwrap();
    git(&raiz, &["add", "foo"]);
    fs::remove_file(raiz.join("foo")).unwrap();
    fs::create_dir(raiz.join("foo")).unwrap();
    fs::write(raiz.join("foo").join("x"), "b").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    let rutas: Vec<String> = d
        .iter()
        .map(|a| a.ruta.to_str().unwrap().replace('\\', "/"))
        .collect();
    assert_eq!(rutas, ["foo/x"], "{d:?}");
}

#[cfg(unix)]
#[test]
fn diff_con_ruta_del_indice_bajo_un_padre_symlink() {
    let (_tmp, raiz) = repo_temporal();
    fs::create_dir(raiz.join("real")).unwrap();
    fs::create_dir(raiz.join("dir")).unwrap();
    fs::write(raiz.join("dir").join("f"), "a").unwrap();
    git(&raiz, &["add", "dir/f"]);
    fs::remove_dir_all(raiz.join("dir")).unwrap();
    std::os::unix::fs::symlink("real", raiz.join("dir")).unwrap();
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    let rutas: Vec<&str> = d.iter().map(|a| a.ruta.to_str().unwrap()).collect();
    assert_eq!(rutas, ["dir"], "{d:?}");
}

/// Archivos bajo `.git/objects` (ordenados) para comprobar que no aparecen objetos nuevos.
fn objetos_sueltos(dir_git: &Path) -> Vec<PathBuf> {
    fn recorrer(d: &Path, salida: &mut Vec<PathBuf>) {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                recorrer(&p, salida);
            } else {
                salida.push(p);
            }
        }
    }
    let mut v = Vec::new();
    recorrer(&dir_git.join("objects"), &mut v);
    v.sort();
    v
}

#[test]
fn diff_no_deja_objetos_en_el_repo_del_usuario() {
    let (tmp, raiz) = repo_temporal();
    let ruta = tmp.path().join("wt-obj");
    let repo = Repo::abrir(&raiz).unwrap();
    repo.crear_worktree("hilo/obj", "main", &ruta).unwrap();
    let wt = Repo::abrir(&ruta).unwrap();

    fs::write(raiz.join("a.txt"), "contenido nuevo del principal").unwrap();
    fs::write(raiz.join("sin-seguir.txt"), "otro contenido").unwrap();
    fs::write(ruta.join("a.txt"), "contenido nuevo del worktree").unwrap();
    let antes = objetos_sueltos(&raiz.join(".git"));

    let d = repo.diff("HEAD").unwrap();
    assert_eq!(d.len(), 2);
    let d = wt.diff("HEAD").unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(objetos_sueltos(&raiz.join(".git")), antes);
}

#[test]
fn diff_con_repo_anidado_sin_commits_no_falla() {
    let (_tmp, raiz) = repo_temporal();
    fs::create_dir_all(raiz.join("scratch")).unwrap();
    git(&raiz.join("scratch"), &["init", "-q"]);
    fs::write(raiz.join("scratch").join("f"), "x").unwrap();
    fs::create_dir_all(raiz.join("hondo").join("interno")).unwrap();
    git(&raiz.join("hondo").join("interno"), &["init", "-q"]);
    fs::write(raiz.join("nuevo.txt"), "n").unwrap();
    let repo = Repo::abrir(&raiz).unwrap();

    let d = repo.diff("HEAD").unwrap();
    let rutas: Vec<&str> = d.iter().map(|a| a.ruta.to_str().unwrap()).collect();
    assert_eq!(rutas, ["nuevo.txt"], "{d:?}");
}

#[test]
fn diff_no_oculta_otros_errores_de_staging() {
    let (_tmp, raiz) = repo_temporal();
    let repo = Repo::abrir(&raiz).unwrap();
    // Un índice del repo ilegible hace fallar el staging; el error debe llegar al llamador.
    fs::write(raiz.join(".git").join("index"), "basura").unwrap();
    assert!(repo.diff("HEAD").is_err());
}

#[test]
fn diff_con_sparse_checkout_ve_lo_editado_fuera_del_cono_y_no_borra_lo_ausente() {
    let (_tmp, raiz) = repo_temporal();
    for d in ["dentro", "fuera"] {
        fs::create_dir(raiz.join(d)).unwrap();
        fs::write(raiz.join(d).join("f.txt"), "uno").unwrap();
        fs::write(raiz.join(d).join("g.txt"), "uno").unwrap();
    }
    git(&raiz, &["add", "-A"]);
    git(&raiz, &["commit", "-q", "-m", "dos dirs"]);
    git(&raiz, &["sparse-checkout", "set", "dentro"]);
    assert!(!raiz.join("fuera").exists());
    let repo = Repo::abrir(&raiz).unwrap();

    // Ausentes por el cono: no son borrados.
    assert!(repo.diff("HEAD").unwrap().is_empty());

    // Un archivo materializado y editado fuera del cono sí aparece; el ausente, no.
    fs::create_dir(raiz.join("fuera")).unwrap();
    fs::write(raiz.join("fuera").join("f.txt"), "editado").unwrap();
    let d = repo.diff("HEAD").unwrap();
    let rutas: Vec<&str> = d.iter().map(|a| a.ruta.to_str().unwrap()).collect();
    assert_eq!(rutas, ["fuera/f.txt"], "{d:?}");
    assert_eq!(d[0].estado, EstadoArchivo::Modificado);

    // Un borrado real dentro del cono sigue siendo borrado.
    fs::remove_file(raiz.join("dentro").join("f.txt")).unwrap();
    let d = repo.diff("HEAD").unwrap();
    assert_eq!(d.len(), 2, "{d:?}");
    assert!(
        d.iter()
            .any(|a| a.ruta == Path::new("dentro/f.txt") && a.estado == EstadoArchivo::Borrado)
    );
}

#[test]
fn diff_ignora_diff_submodule_log_de_la_config() {
    let (_tmp, raiz) = repo_temporal();
    git(&raiz, &["config", "diff.submodule", "log"]);
    let sub = raiz.join("sub");
    fs::create_dir(&sub).unwrap();
    git(&sub, &["init", "-q", "--initial-branch=main"]);
    fs::write(sub.join("x"), "x").unwrap();
    git(&sub, &["add", "x"]);
    git(
        &sub,
        &[
            "-c",
            "user.name=S",
            "-c",
            "user.email=s@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "sub",
        ],
    );
    let repo = Repo::abrir(&raiz).unwrap();
    let d = repo.diff("HEAD").unwrap();
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].ruta, Path::new("sub"));
    assert_eq!(d[0].estado, EstadoArchivo::Anadido);
}
