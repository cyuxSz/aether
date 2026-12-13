//! Tests deterministas del almacén de secretos con el backend en memoria.

use std::time::Duration;

use aether_procesos::{Linea, Spec, lanzar};
use aether_secretos::{
    AlmacenMemoria, AlmacenSecretos, Ambito, ClaveSecreto, ConfirmacionLocal, EntornoSecreto,
    ErrorSecretos, IdProyecto, MAX_BYTES_VALOR, MAX_SECRETOS_POR_AMBITO, MIN_BYTES_TOKEN,
    MetadatoSecreto, NombreSecreto, ReferenciaEnv, SERVICIO, Secreto, SolicitudEscritura,
    TokensDispositivo, VistaRemota, resolver_entorno,
};

const VALOR: &str = "v4lor-muy-s3creto-de-prueba";
const TOKEN: &str = "tok-0123456789abcdef0123456789abcdef";

/// `true` si `$t` implementa `$tr`. Sondea sin instanciar el tipo.
macro_rules! implementa {
    ($t:ty: $tr:path) => {{
        struct Sonda<T: ?Sized>(std::marker::PhantomData<T>);
        #[allow(dead_code)]
        trait NoImplementa {
            const SI: bool = false;
        }
        impl<T: ?Sized> NoImplementa for Sonda<T> {}
        #[allow(dead_code)]
        impl<T: ?Sized + $tr> Sonda<T> {
            const SI: bool = true;
        }
        <Sonda<$t>>::SI
    }};
}

fn nombre(s: &str) -> NombreSecreto {
    NombreSecreto::new(s).expect("nombre válido")
}

fn global(s: &str) -> ClaveSecreto {
    ClaveSecreto::new(Ambito::Global, nombre(s))
}

fn proyecto(id: &str, s: &str) -> ClaveSecreto {
    let id = IdProyecto::new(id).expect("id válido");
    ClaveSecreto::new(Ambito::Proyecto(id), nombre(s))
}

fn secreto(v: &str) -> Secreto {
    Secreto::nuevo(v).expect("valor válido")
}

// --- Nombres y claves ---

#[test]
fn el_servicio_es_aether() {
    assert_eq!(SERVICIO, "aether");
}

#[test]
fn nombres_validos() {
    for n in [
        "API_KEY",
        "token",
        "a",
        "_x",
        "clave.uno",
        "clave-dos",
        "A1_b2",
    ] {
        assert!(NombreSecreto::new(n).is_ok(), "debería aceptar {n:?}");
    }
    assert!(NombreSecreto::new(&"a".repeat(64)).is_ok());
}

#[test]
fn nombres_invalidos() {
    let largo = "a".repeat(65);
    for n in [
        "",
        ".oculto",
        "-guion",
        "con/barra",
        "con:dos",
        "con espacio",
        "tab\t",
        "nul\0",
        "salto\n",
        "ñandú",
        "..",
        largo.as_str(),
    ] {
        assert!(
            matches!(NombreSecreto::new(n), Err(ErrorSecretos::NombreInvalido(_))),
            "debería rechazar {n:?}"
        );
    }
}

#[test]
fn ids_de_proyecto_validados() {
    assert!(IdProyecto::new("0193a8c2-7b1e-7c3d-9f00-1234567890ab").is_ok());
    for id in ["", "a/b", "a:b", ".x", "con espacio"] {
        assert!(
            matches!(IdProyecto::new(id), Err(ErrorSecretos::NombreInvalido(_))),
            "debería rechazar {id:?}"
        );
    }
}

#[test]
fn clave_en_texto_namespaced_y_reversible() {
    let g = global("API_KEY");
    assert_eq!(g.como_texto(), "global/API_KEY");
    let p = proyecto("p1", "DB_PASS");
    assert_eq!(p.como_texto(), "proyecto:p1/DB_PASS");
    let d = ClaveSecreto::new(Ambito::Dispositivos, nombre("telefono"));
    assert_eq!(d.como_texto(), "dispositivo/telefono");

    for c in [g, p, d] {
        let vuelta = ClaveSecreto::desde_texto(&c.como_texto()).expect("parsea");
        assert_eq!(vuelta, c);
    }
}

#[test]
fn clave_en_texto_invalida_se_rechaza() {
    for t in [
        "",
        "global",
        "global/",
        "otro/API_KEY",
        "proyecto:/X",
        "proyecto/X",
        "global/a/b",
        "global/.x",
    ] {
        assert!(
            ClaveSecreto::desde_texto(t).is_err(),
            "debería rechazar {t:?}"
        );
    }
}

#[test]
fn la_clave_se_serializa_como_texto_y_valida_al_leer() {
    let c = proyecto("p1", "TOKEN");
    let json = serde_json::to_string(&c).expect("serializa");
    assert_eq!(json, "\"proyecto:p1/TOKEN\"");
    let vuelta: ClaveSecreto = serde_json::from_str(&json).expect("deserializa");
    assert_eq!(vuelta, c);
    assert!(serde_json::from_str::<ClaveSecreto>("\"global/con espacio\"").is_err());
    assert!(serde_json::from_str::<NombreSecreto>("\"a/b\"").is_err());
}

// --- Secreto ---

#[test]
fn secreto_expone_su_valor_solo_explicitamente() {
    let s = secreto(VALOR);
    assert_eq!(s.exponer(), VALOR);
}

#[test]
fn secreto_debug_redacta_el_valor() {
    let s = secreto(VALOR);
    let dbg = format!("{s:?}");
    assert!(!dbg.contains(VALOR), "Debug filtra el valor: {dbg}");
    let dbg_alt = format!("{s:#?}");
    assert!(!dbg_alt.contains(VALOR));
}

#[test]
fn secreto_no_es_display_ni_clone_ni_serializable() {
    assert!(!implementa!(Secreto: std::fmt::Display));
    assert!(!implementa!(Secreto: Clone));
    assert!(!implementa!(Secreto: serde::Serialize));
    assert!(implementa!(Secreto: std::fmt::Debug));
    assert!(implementa!(Secreto: Send));
    assert!(implementa!(Secreto: Sync));
}

#[test]
fn secreto_valida_el_valor() {
    assert!(matches!(
        Secreto::nuevo(""),
        Err(ErrorSecretos::ValorInvalido(_))
    ));
    assert!(matches!(
        Secreto::nuevo("a\0b"),
        Err(ErrorSecretos::ValorInvalido(_))
    ));
    assert!(Secreto::nuevo("x".repeat(MAX_BYTES_VALOR)).is_ok());
    assert!(matches!(
        Secreto::nuevo("x".repeat(MAX_BYTES_VALOR + 1)),
        Err(ErrorSecretos::ValorInvalido(_))
    ));
}

#[test]
fn los_errores_de_valor_no_incluyen_el_valor() {
    let marca = format!("{VALOR}\0");
    let e = Secreto::nuevo(marca).expect_err("rechaza NUL");
    assert!(!e.to_string().contains(VALOR));
    assert!(!format!("{e:?}").contains(VALOR));

    let largo = format!("{VALOR}{}", "x".repeat(MAX_BYTES_VALOR));
    let e = Secreto::nuevo(largo).expect_err("rechaza largo");
    assert!(!e.to_string().contains(VALOR));
    assert!(!format!("{e:?}").contains(VALOR));
}

// --- Almacén en memoria ---

#[test]
fn guardar_leer_y_borrar() {
    let a = AlmacenMemoria::new();
    let c = global("API_KEY");
    assert!(!a.existe(&c).unwrap());
    a.guardar(&c, &secreto(VALOR)).unwrap();
    assert!(a.existe(&c).unwrap());
    assert_eq!(a.leer_valor(&c).unwrap().exponer(), VALOR);
    assert!(a.borrar(&c).unwrap());
    assert!(
        !a.borrar(&c).unwrap(),
        "borrar lo inexistente devuelve false"
    );
    assert!(matches!(
        a.leer_valor(&c),
        Err(ErrorSecretos::NoEncontrado(_))
    ));
}

#[test]
fn guardar_sobrescribe() {
    let a = AlmacenMemoria::new();
    let c = global("API_KEY");
    a.guardar(&c, &secreto("uno")).unwrap();
    a.guardar(&c, &secreto("dos")).unwrap();
    assert_eq!(a.leer_valor(&c).unwrap().exponer(), "dos");
    assert_eq!(a.listar(&Ambito::Global).unwrap().len(), 1);
}

#[test]
fn listar_devuelve_solo_nombres_ordenados_del_ambito() {
    let a = AlmacenMemoria::new();
    a.guardar(&global("ZETA"), &secreto(VALOR)).unwrap();
    a.guardar(&global("ALFA"), &secreto(VALOR)).unwrap();
    a.guardar(&proyecto("p1", "OTRO"), &secreto(VALOR)).unwrap();
    a.guardar(&proyecto("p2", "AJENO"), &secreto(VALOR))
        .unwrap();

    let g = a.listar(&Ambito::Global).unwrap();
    assert_eq!(g, vec![nombre("ALFA"), nombre("ZETA")]);

    let p1 = Ambito::Proyecto(IdProyecto::new("p1").unwrap());
    assert_eq!(a.listar(&p1).unwrap(), vec![nombre("OTRO")]);

    let dbg = format!("{g:?}");
    assert!(!dbg.contains(VALOR));
}

#[test]
fn los_ambitos_estan_aislados() {
    let a = AlmacenMemoria::new();
    a.guardar(&proyecto("p1", "TOKEN"), &secreto("del-p1"))
        .unwrap();
    a.guardar(&proyecto("p2", "TOKEN"), &secreto("del-p2"))
        .unwrap();
    a.guardar(&global("TOKEN"), &secreto("global")).unwrap();
    assert_eq!(
        a.leer_valor(&proyecto("p1", "TOKEN")).unwrap().exponer(),
        "del-p1"
    );
    assert_eq!(
        a.leer_valor(&proyecto("p2", "TOKEN")).unwrap().exponer(),
        "del-p2"
    );
    assert!(a.borrar(&proyecto("p1", "TOKEN")).unwrap());
    assert!(a.existe(&proyecto("p2", "TOKEN")).unwrap());
    assert!(a.existe(&global("TOKEN")).unwrap());
}

#[test]
fn el_ambito_tiene_un_limite_de_secretos() {
    let a = AlmacenMemoria::new();
    for i in 0..MAX_SECRETOS_POR_AMBITO {
        a.guardar(&global(&format!("S{i}")), &secreto(VALOR))
            .unwrap();
    }
    assert!(matches!(
        a.guardar(&global("UNO_MAS"), &secreto(VALOR)),
        Err(ErrorSecretos::AmbitoLleno)
    ));
    // Sobrescribir uno existente sigue permitido con el ámbito lleno.
    a.guardar(&global("S0"), &secreto("nuevo")).unwrap();
    // Otro ámbito no se ve afectado.
    a.guardar(&proyecto("p1", "UNO_MAS"), &secreto(VALOR))
        .unwrap();
}

#[test]
fn el_almacen_se_usa_como_objeto_de_rasgo() {
    let a = AlmacenMemoria::new();
    let dinamico: &dyn AlmacenSecretos = &a;
    dinamico.guardar(&global("X"), &secreto(VALOR)).unwrap();
    assert!(dinamico.existe(&global("X")).unwrap());
    assert!(implementa!(AlmacenMemoria: Send));
    assert!(implementa!(AlmacenMemoria: Sync));
}

// --- Inyección en el entorno de procesos hijos ---

#[test]
fn referencia_env_valida_el_nombre_de_variable() {
    let c = global("API_KEY");
    assert!(ReferenciaEnv::new("OPENAI_API_KEY", c.clone()).is_ok());
    assert!(ReferenciaEnv::new("_X1", c.clone()).is_ok());
    for v in ["", "1ABC", "CON-GUION", "CON ESPACIO", "A=B", "NUL\0", "ÑU"] {
        assert!(
            matches!(
                ReferenciaEnv::new(v, c.clone()),
                Err(ErrorSecretos::NombreInvalido(_))
            ),
            "debería rechazar {v:?}"
        );
    }
}

#[test]
fn la_referencia_serializada_solo_lleva_nombres() {
    let r = ReferenciaEnv::new("API_KEY", proyecto("p1", "API_KEY")).unwrap();
    let json = serde_json::to_value(&r).expect("serializa");
    assert_eq!(
        json,
        serde_json::json!({"variable": "API_KEY", "clave": "proyecto:p1/API_KEY"})
    );
    let vuelta: ReferenciaEnv = serde_json::from_value(json).expect("deserializa");
    assert_eq!(vuelta, r);
    assert!(
        serde_json::from_value::<ReferenciaEnv>(
            serde_json::json!({"variable": "A=B", "clave": "global/X"})
        )
        .is_err()
    );
}

#[test]
fn resolver_entorno_lee_los_valores() {
    let a = AlmacenMemoria::new();
    a.guardar(&global("API_KEY"), &secreto(VALOR)).unwrap();
    a.guardar(&proyecto("p1", "DB"), &secreto("otro")).unwrap();
    let refs = [
        ReferenciaEnv::new("API_KEY", global("API_KEY")).unwrap(),
        ReferenciaEnv::new("DB_PASS", proyecto("p1", "DB")).unwrap(),
    ];
    let e = resolver_entorno(&a, &refs).unwrap();
    assert_eq!(e.variables(), vec!["API_KEY", "DB_PASS"]);
}

#[test]
fn resolver_entorno_falla_si_falta_un_secreto_sin_filtrar_otros() {
    let a = AlmacenMemoria::new();
    a.guardar(&global("API_KEY"), &secreto(VALOR)).unwrap();
    let refs = [
        ReferenciaEnv::new("API_KEY", global("API_KEY")).unwrap(),
        ReferenciaEnv::new("FALTA", global("FALTA")).unwrap(),
    ];
    let e = resolver_entorno(&a, &refs).expect_err("debe fallar");
    assert!(matches!(e, ErrorSecretos::NoEncontrado(_)));
    let texto = e.to_string();
    assert!(texto.contains("global/FALTA"), "nombra la clave: {texto}");
    assert!(!texto.contains(VALOR));
}

#[test]
fn resolver_entorno_rechaza_variables_duplicadas() {
    let a = AlmacenMemoria::new();
    a.guardar(&global("A"), &secreto(VALOR)).unwrap();
    a.guardar(&global("B"), &secreto(VALOR)).unwrap();
    let refs = [
        ReferenciaEnv::new("X", global("A")).unwrap(),
        ReferenciaEnv::new("X", global("B")).unwrap(),
    ];
    assert!(matches!(
        resolver_entorno(&a, &refs),
        Err(ErrorSecretos::NombreInvalido(_))
    ));
}

#[test]
fn resolver_entorno_no_lee_tokens_de_dispositivo() {
    let a = AlmacenMemoria::new();
    let c = ClaveSecreto::new(Ambito::Dispositivos, nombre("telefono"));
    a.guardar(&c, &secreto(TOKEN)).unwrap();
    let refs = [ReferenciaEnv::new("TOKEN", c).unwrap()];
    assert!(matches!(
        resolver_entorno(&a, &refs),
        Err(ErrorSecretos::Prohibido(_))
    ));
}

#[test]
fn el_entorno_resuelto_no_filtra_valores() {
    let a = AlmacenMemoria::new();
    a.guardar(&global("API_KEY"), &secreto(VALOR)).unwrap();
    let refs = [ReferenciaEnv::new("API_KEY", global("API_KEY")).unwrap()];
    let e = resolver_entorno(&a, &refs).unwrap();
    let dbg = format!("{e:?}");
    assert!(dbg.contains("API_KEY"));
    assert!(!dbg.contains(VALOR), "Debug filtra el valor: {dbg}");
    assert!(!implementa!(EntornoSecreto: Clone));
    assert!(!implementa!(EntornoSecreto: serde::Serialize));
    assert!(!implementa!(EntornoSecreto: std::fmt::Display));
}

fn spec_que_imprime(var: &str) -> Spec {
    if cfg!(windows) {
        Spec::new("cmd").args(["/D", "/C", &format!("echo %{var}%")])
    } else {
        Spec::new("sh").args(["-c", &format!("printf '%s\\n' \"${var}\"")])
    }
}

#[tokio::test]
async fn el_proceso_hijo_recibe_el_secreto_en_su_entorno() {
    let a = AlmacenMemoria::new();
    a.guardar(&global("API_KEY"), &secreto(VALOR)).unwrap();
    let refs = [ReferenciaEnv::new("AETHER_PRUEBA_SECRETO", global("API_KEY")).unwrap()];
    let entorno = resolver_entorno(&a, &refs).unwrap();
    let spec = entorno.aplicar(spec_que_imprime("AETHER_PRUEBA_SECRETO"));
    let mut p = lanzar(spec).expect("lanza el hijo");

    let mut lineas = Vec::new();
    while let Some(l) = tokio::time::timeout(Duration::from_secs(30), p.siguiente_linea())
        .await
        .expect("tiempo agotado")
    {
        if let Linea::Cruda(t) = l {
            lineas.push(t.trim_end().to_owned());
        }
    }
    let fin = p.esperar().await.expect("termina");
    assert!(fin.exito());
    assert!(
        lineas.iter().any(|l| l == VALOR),
        "el hijo no recibió el valor"
    );
}

// --- Vista remota (teléfono) ---

#[test]
fn la_vista_remota_lista_metadatos_sin_valores() {
    let a = AlmacenMemoria::new();
    a.guardar(&global("API_KEY"), &secreto(VALOR)).unwrap();
    a.guardar(&global("OTRO"), &secreto(VALOR)).unwrap();
    let v = VistaRemota::new(&a);
    let lista = v.listar(&Ambito::Global).unwrap();
    assert_eq!(lista.len(), 2);
    assert_eq!(lista[0].clave, global("API_KEY"));

    let json = serde_json::to_string(&lista).expect("serializa");
    assert!(
        !json.contains(VALOR),
        "la vista remota filtra el valor: {json}"
    );
    assert_eq!(
        serde_json::to_value(&lista[0]).unwrap(),
        serde_json::json!({"clave": "global/API_KEY"})
    );
    assert!(!format!("{lista:?}").contains(VALOR));
    assert!(implementa!(MetadatoSecreto: serde::Serialize));
}

#[test]
fn la_vista_remota_no_ve_tokens_de_dispositivo() {
    let a = AlmacenMemoria::new();
    a.guardar(
        &ClaveSecreto::new(Ambito::Dispositivos, nombre("telefono")),
        &secreto(TOKEN),
    )
    .unwrap();
    let v = VistaRemota::new(&a);
    assert!(matches!(
        v.listar(&Ambito::Dispositivos),
        Err(ErrorSecretos::Prohibido(_))
    ));
}

#[test]
fn la_escritura_remota_queda_pendiente_hasta_confirmar_en_el_escritorio() {
    let a = AlmacenMemoria::new();
    let v = VistaRemota::new(&a);
    let c = global("NUEVO");
    let sol = v
        .solicitar_escritura(c.clone(), secreto(VALOR))
        .expect("solicitud creada");
    assert_eq!(sol.clave(), &c);
    assert!(!a.existe(&c).unwrap(), "no se escribe sin confirmar");
    assert!(!format!("{sol:?}").contains(VALOR));

    sol.confirmar(&a, ConfirmacionLocal::del_escritorio())
        .unwrap();
    assert_eq!(a.leer_valor(&c).unwrap().exponer(), VALOR);
}

#[test]
fn rechazar_una_solicitud_no_escribe_nada() {
    let a = AlmacenMemoria::new();
    let v = VistaRemota::new(&a);
    let c = global("NUEVO");
    let sol = v.solicitar_escritura(c.clone(), secreto(VALOR)).unwrap();
    drop(sol);
    assert!(!a.existe(&c).unwrap());
}

#[test]
fn la_escritura_remota_no_sobrescribe() {
    let a = AlmacenMemoria::new();
    let c = global("API_KEY");
    a.guardar(&c, &secreto("original")).unwrap();
    let v = VistaRemota::new(&a);
    assert!(matches!(
        v.solicitar_escritura(c.clone(), secreto(VALOR)),
        Err(ErrorSecretos::YaExiste(_))
    ));

    // Si aparece entre la solicitud y la confirmación, tampoco se pisa.
    let c2 = global("CARRERA");
    let sol = v.solicitar_escritura(c2.clone(), secreto(VALOR)).unwrap();
    a.guardar(&c2, &secreto("local")).unwrap();
    assert!(matches!(
        sol.confirmar(&a, ConfirmacionLocal::del_escritorio()),
        Err(ErrorSecretos::YaExiste(_))
    ));
    assert_eq!(a.leer_valor(&c2).unwrap().exponer(), "local");
    assert_eq!(a.leer_valor(&c).unwrap().exponer(), "original");
}

#[test]
fn la_escritura_remota_no_toca_tokens_de_dispositivo() {
    let a = AlmacenMemoria::new();
    let v = VistaRemota::new(&a);
    let c = ClaveSecreto::new(Ambito::Dispositivos, nombre("intruso"));
    assert!(matches!(
        v.solicitar_escritura(c, secreto(TOKEN)),
        Err(ErrorSecretos::Prohibido(_))
    ));
}

#[test]
fn la_solicitud_no_se_puede_copiar_ni_serializar() {
    assert!(!implementa!(SolicitudEscritura: Clone));
    assert!(!implementa!(SolicitudEscritura: serde::Serialize));
    assert!(!implementa!(SolicitudEscritura: std::fmt::Display));
    assert!(!implementa!(ConfirmacionLocal: serde::Deserialize<'static>));
    assert!(!implementa!(ConfirmacionLocal: Default));
}

// --- Tokens de dispositivos emparejados ---

#[test]
fn registrar_verificar_y_revocar_un_dispositivo() {
    let a = AlmacenMemoria::new();
    let t = TokensDispositivo::new(&a);
    t.registrar(&nombre("telefono"), &secreto(TOKEN)).unwrap();
    assert_eq!(t.dispositivos().unwrap(), vec![nombre("telefono")]);
    assert_eq!(t.verificar(TOKEN).unwrap(), Some(nombre("telefono")));
    assert_eq!(
        t.verificar("tok-otro-que-no-existe-0000000000000").unwrap(),
        None
    );
    assert_eq!(t.verificar("").unwrap(), None);

    assert!(t.revocar(&nombre("telefono")).unwrap());
    assert!(!t.revocar(&nombre("telefono")).unwrap());
    assert_eq!(t.verificar(TOKEN).unwrap(), None);
    assert!(t.dispositivos().unwrap().is_empty());
}

#[test]
fn los_tokens_viven_en_el_ambito_de_dispositivos() {
    let a = AlmacenMemoria::new();
    let t = TokensDispositivo::new(&a);
    t.registrar(&nombre("telefono"), &secreto(TOKEN)).unwrap();
    assert!(a.listar(&Ambito::Global).unwrap().is_empty());
    assert_eq!(
        a.listar(&Ambito::Dispositivos).unwrap(),
        vec![nombre("telefono")]
    );
}

#[test]
fn los_tokens_cortos_se_rechazan() {
    let a = AlmacenMemoria::new();
    let t = TokensDispositivo::new(&a);
    assert!(matches!(
        t.registrar(&nombre("telefono"), &secreto("corto")),
        Err(ErrorSecretos::ValorInvalido(_))
    ));
    assert!(t.dispositivos().unwrap().is_empty());
}

#[test]
fn varios_dispositivos_se_distinguen() {
    let a = AlmacenMemoria::new();
    let t = TokensDispositivo::new(&a);
    let otro = "tok-fedcba9876543210fedcba9876543210";
    t.registrar(&nombre("telefono"), &secreto(TOKEN)).unwrap();
    t.registrar(&nombre("tableta"), &secreto(otro)).unwrap();
    assert_eq!(t.verificar(otro).unwrap(), Some(nombre("tableta")));
    assert!(t.revocar(&nombre("tableta")).unwrap());
    assert_eq!(t.verificar(TOKEN).unwrap(), Some(nombre("telefono")));
    assert_eq!(t.verificar(otro).unwrap(), None);
}

#[test]
fn crear_no_sobrescribe_un_secreto_existente() {
    let a = AlmacenMemoria::new();
    let c = global("API_KEY");
    a.crear(&c, &secreto("original")).unwrap();
    assert_eq!(a.leer_valor(&c).unwrap().exponer(), "original");

    match a.crear(&c, &secreto(VALOR)) {
        Err(ErrorSecretos::YaExiste(texto)) => assert_eq!(texto, "global/API_KEY"),
        otro => panic!("se esperaba YaExiste: {otro:?}"),
    }
    assert_eq!(a.leer_valor(&c).unwrap().exponer(), "original");
    assert_eq!(a.listar(&Ambito::Global).unwrap(), vec![nombre("API_KEY")]);
}

#[test]
fn verificar_rechaza_candidatos_cortos_o_demasiado_largos() {
    let a = AlmacenMemoria::new();
    let t = TokensDispositivo::new(&a);
    t.registrar(&nombre("telefono"), &secreto(TOKEN)).unwrap();
    assert_eq!(t.verificar("corto").unwrap(), None);
    assert_eq!(t.verificar(&TOKEN[..MIN_BYTES_TOKEN - 1]).unwrap(), None);
    assert_eq!(t.verificar(&"x".repeat(MAX_BYTES_VALOR + 1)).unwrap(), None);
    assert_eq!(t.verificar(TOKEN).unwrap(), Some(nombre("telefono")));
}

#[test]
fn un_token_corto_guardado_a_mano_nunca_verifica() {
    let a = AlmacenMemoria::new();
    let corto = "abc";
    a.guardar(
        &ClaveSecreto::new(Ambito::Dispositivos, nombre("intruso")),
        &secreto(corto),
    )
    .unwrap();
    let t = TokensDispositivo::new(&a);
    t.registrar(&nombre("telefono"), &secreto(TOKEN)).unwrap();
    assert_eq!(t.verificar(corto).unwrap(), None);

    // Tampoco justo por debajo del mínimo.
    let corto_largo = "a".repeat(MIN_BYTES_TOKEN - 1);
    a.guardar(
        &ClaveSecreto::new(Ambito::Dispositivos, nombre("intruso2")),
        &secreto(&corto_largo),
    )
    .unwrap();
    assert_eq!(t.verificar(&corto_largo).unwrap(), None);
    assert_eq!(t.verificar(TOKEN).unwrap(), Some(nombre("telefono")));
}
