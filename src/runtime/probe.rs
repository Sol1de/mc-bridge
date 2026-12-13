use crate::{BridgeError, Environment, Result, runtime::backend::describe_throwable};
use jvm_link::jni::{
    self, Env,
    objects::{JByteArray, JClass, JObject, JObjectArray, JString},
    refs::Global,
    signature::{RuntimeFieldSignature, RuntimeMethodSignature},
    strings::JNIStr,
};
use mc_mappings::{ClassId, Dataset, Launcher, Loader, MethodId, ResolveError, Selection};
use std::{ffi::CStr, sync::OnceLock};

/// Bootstrap probe class names (binary dotted names for `Class.forName(..., false, loader)`).
/// None of these are Minecraft classes, preventing circular dependency on mappings.
const LUNAR_MARKERS: &[&str] = &[
    "com.moonsworth.lunar.genesis.Genesis",
    "com.moonsworth.lunar.ichor.api.IchorAPI",
];
const FABRIC_MARKER: &str = "net.fabricmc.loader.api.FabricLoader";
const FORGE_MARKER: &str = "net.minecraftforge.fml.loading.FMLLoader";
const QUILT_MARKER: &str = "org.quiltmc.loader.api.QuiltLoader";
const NEOFORGE_MARKER: &str = "net.neoforged.fml.loading.FMLLoader";
/// FML `Loader` of legacy Forge (1.7.10, then 1.8 to 1.8.9), holding `MC_VERSION`.
const LEGACY_FORGE_LOADERS: &[&str] = &[
    "cpw.mods.fml.common.Loader",
    "net.minecraftforge.fml.common.Loader",
];
const PROOF_CLIENT_SYMBOL: &str = "minecraft.client";
const PROOF_INSTANCE_SYMBOL: &str = "minecraft.client.get_instance";
const VERSION_RESOURCE: &str = "version.json";
const MAX_VERSION_JSON_BYTES: usize = 64 * 1024;

pub(crate) struct DetectedSession {
    pub(crate) environment: Environment,
    pub(crate) selection: Selection<'static>,
    pub(crate) game_class_loader: Global<JObject<'static>>,
}

#[derive(Debug, Default)]
struct ProbeReport {
    lunar: bool,
    fabric: bool,
    forge: bool,
    quilt: bool,
    neoforge: bool,
    versions: Vec<String>,
    /// No `version.json` was found: the version comes from legacy FML or the client class.
    legacy: bool,
}

pub(crate) fn dataset() -> Result<&'static Dataset> {
    static DATASET: OnceLock<std::result::Result<Dataset, String>> = OnceLock::new();
    match DATASET.get_or_init(|| {
        let ds = Dataset::minecraft_v1().map_err(|e| e.to_string())?;
        if ds.data_version.get() < 2 {
            return Err(format!(
                "mc-mappings data_version {} is unsupported (requires >= 2)",
                ds.data_version.get()
            ));
        }
        Ok(ds)
    }) {
        Ok(dataset) => Ok(dataset),
        Err(message) => Err(BridgeError::Mapping {
            symbol: "<dataset>".to_owned(),
            source: ResolveError::InvalidData(message.clone()),
        }),
    }
}

/// Resolves a pure bootstrap probe report into an `Environment` and `mc-mappings` `Selection`.
fn resolve_detected_environment(
    report: &ProbeReport,
) -> Result<(String, Environment, Selection<'static>)> {
    let mut unsupported_loaders = Vec::new();
    if report.quilt {
        unsupported_loaders.push("Quilt");
    }
    if report.neoforge {
        unsupported_loaders.push("NeoForge");
    }
    if !unsupported_loaders.is_empty() {
        return Err(BridgeError::UnsupportedEnvironment {
            detected: None,
            reason: format!(
                "unsupported mod loader detected: {}",
                unsupported_loaders.join(" + ")
            ),
        });
    }

    let loader = match (report.fabric, report.forge) {
        (true, true) => {
            return Err(BridgeError::UnsupportedEnvironment {
                detected: None,
                reason: "ambiguous mod loader: both Fabric and Forge markers are present"
                    .to_owned(),
            });
        }
        (true, false) => Loader::Fabric,
        (false, true) => Loader::Forge,
        (false, false) => Loader::None,
    };

    let launcher = if report.lunar {
        Launcher::Lunar
    } else {
        Launcher::Standard
    };

    let mut unique_versions: Vec<&str> = Vec::new();
    for version in &report.versions {
        if !unique_versions.contains(&version.as_str()) {
            unique_versions.push(version.as_str());
        }
    }
    let raw_version = match unique_versions.as_slice() {
        [] => {
            return Err(BridgeError::UnsupportedEnvironment {
                detected: None,
                reason: "could not determine the Minecraft version: no version.json, legacy \
                         Forge loader or known client class on any classloader"
                    .to_owned(),
            });
        }
        [single] => (*single).to_owned(),
        many => {
            return Err(BridgeError::UnsupportedEnvironment {
                detected: None,
                reason: format!(
                    "ambiguous Minecraft version across classloaders: {}",
                    many.join(", ")
                ),
            });
        }
    };

    let selection = match dataset()?.select(&raw_version, launcher, loader) {
        Ok(selection) => selection,
        Err(ResolveError::UnsupportedConfiguration { .. }) => {
            return Err(BridgeError::UnsupportedEnvironment {
                detected: Some(Environment {
                    minecraft_version: raw_version.clone(),
                    launcher,
                    loader,
                }),
                reason: format!(
                    "configuration ({raw_version:?}, {}, {}) is not supported by mc-mappings",
                    launcher.as_str(),
                    loader.as_str()
                ),
            });
        }
        Err(source) => {
            return Err(BridgeError::Mapping {
                symbol: "<configuration>".to_owned(),
                source,
            });
        }
    };

    let environment = Environment {
        minecraft_version: selection.configuration.minecraft_version.clone(),
        launcher: selection.configuration.launcher,
        loader: selection.configuration.loader,
    };

    Ok((raw_version, environment, selection))
}

/// Detects the Minecraft environment without circular mapping lookups, selects the
/// `mc-mappings` profile, proves `minecraft.client` loads, and returns the game classloader.
pub(crate) fn detect_and_prove(env: &mut Env<'_>) -> Result<DetectedSession> {
    // Ensure headroom for all discovered ClassLoaders plus temporaries under -Xcheck:jni.
    env.ensure_local_capacity(64)
        .map_err(|e| map_local_jni_error(env, e))?;

    let loaders = collect_candidate_class_loaders(env)?;
    if loaders.is_empty() {
        return Err(BridgeError::UnsupportedEnvironment {
            detected: None,
            reason: "no Java classloaders discovered in host JVM".to_owned(),
        });
    }

    let mut report = ProbeReport::default();
    for loader in &loaders {
        if !report.lunar {
            for marker in LUNAR_MARKERS {
                if has_class(env, loader, marker)? {
                    report.lunar = true;
                    break;
                }
            }
        }
        if !report.fabric && has_class(env, loader, FABRIC_MARKER)? {
            report.fabric = true;
        }
        if !report.forge && has_class(env, loader, FORGE_MARKER)? {
            report.forge = true;
        }
        if !report.quilt && has_class(env, loader, QUILT_MARKER)? {
            report.quilt = true;
        }
        if !report.neoforge && has_class(env, loader, NEOFORGE_MARKER)? {
            report.neoforge = true;
        }
        if let Some(version_id) = read_version_id(env, loader)? {
            report.versions.push(version_id);
        }
    }

    // 1.7.10 to 1.8.9 client jars ship no version.json.
    if report.versions.is_empty() {
        report.legacy = true;
        for loader in &loaders {
            if let Some(version) = read_legacy_forge_version(env, loader)? {
                report.forge = true;
                report.versions.push(version);
            }
        }
        if report.versions.is_empty() {
            report.versions = fingerprint_versions(env, &loaders)?;
        }
    }

    let (raw_version, environment, selection) = resolve_detected_environment(&report)?;
    let client_id: ClassId = PROOF_CLIENT_SYMBOL
        .parse()
        .map_err(|e| BridgeError::Mapping {
            symbol: PROOF_CLIENT_SYMBOL.to_owned(),
            source: ResolveError::InvalidData(format!("invalid static class id: {e}")),
        })?;
    let client_runtime = selection
        .class(&client_id)
        .map_err(|source| BridgeError::Mapping {
            symbol: PROOF_CLIENT_SYMBOL.to_owned(),
            source,
        })?
        .runtime_name;
    let client_binary = internal_to_binary_name(client_runtime);

    let mut matched_class: Option<JClass<'_>> = None;
    let mut fallback_loader_index: Option<usize> = None;

    for (index, loader) in loaders.iter().enumerate() {
        let Some(cls) = find_loaded_class(env, loader, &client_binary)? else {
            continue;
        };
        if let Some(existing) = matched_class.as_ref() {
            let same = env
                .is_same_object(existing, &cls)
                .map_err(|e| map_local_jni_error(env, e))?;
            env.delete_local_ref(cls);
            if !same {
                return Err(BridgeError::UnsupportedEnvironment {
                    detected: Some(environment),
                    reason: format!(
                        "ambiguous game classloader: multiple distinct {PROOF_CLIENT_SYMBOL} classes loaded"
                    ),
                });
            }
        } else {
            matched_class = Some(cls);
            fallback_loader_index = Some(index);
        }
    }

    let Some(client_class) = matched_class else {
        return Err(BridgeError::UnsupportedEnvironment {
            detected: Some(environment),
            reason: format!(
                "could not find loaded {PROOF_CLIENT_SYMBOL} class in any candidate classloader"
            ),
        });
    };

    let defining_loader = env
        .call_method(
            &client_class,
            jstr(c"getClassLoader"),
            msig("()Ljava/lang/ClassLoader;").method_signature(),
            &[],
        )
        .and_then(|v| v.l())
        .map_err(|e| map_local_jni_error(env, e))?;
    env.delete_local_ref(client_class);

    let game_loader = if defining_loader.is_null() {
        env.delete_local_ref(defining_loader);
        let fallback = &loaders[fallback_loader_index.expect("matched class has loader index")];
        env.new_local_ref(fallback)
            .map_err(|e| map_local_jni_error(env, e))?
    } else {
        defining_loader
    };

    // Prove the game classloader itself serves the same version.json (prevents pairing
    // version.json from one unrelated classloader with a class from another), or none at all
    // for a legacy version.
    let loader_version = read_version_id(env, &game_loader)?;
    let expected_version = (!report.legacy).then_some(raw_version.as_str());
    if loader_version.as_deref() != expected_version {
        env.delete_local_ref(game_loader);
        return Err(BridgeError::UnsupportedEnvironment {
            detected: Some(environment),
            reason: format!(
                "game classloader for {PROOF_CLIENT_SYMBOL} does not serve matching {VERSION_RESOURCE}"
            ),
        });
    }

    let game_class_loader = env
        .new_global_ref(&game_loader)
        .map_err(|e| map_local_jni_error(env, e))?;
    env.delete_local_ref(game_loader);

    Ok(DetectedSession {
        environment,
        selection,
        game_class_loader,
    })
}

/// Loads a class by slash-separated JVM internal name through the given `ClassLoader`
/// without running its static initializer (`Class.forName(dotted, false, loader)`).
pub(crate) fn load_class<'local>(
    env: &mut Env<'local>,
    loader: &JObject<'local>,
    internal_name: &str,
) -> jvm_link::Result<JClass<'local>> {
    let dotted = internal_to_binary_name(internal_name);
    let jname = env.new_string(&dotted)?;
    let result = env.call_static_method(
        jstr(c"java/lang/Class"),
        jstr(c"forName"),
        msig("(Ljava/lang/String;ZLjava/lang/ClassLoader;)Ljava/lang/Class;").method_signature(),
        &[(&jname).into(), false.into(), loader.into()],
    );
    env.delete_local_ref(jname);
    let obj = result?.l()?;
    Ok(unsafe { JClass::from_raw(env, obj.into_raw()) })
}

pub(crate) fn jstr(c: &'static CStr) -> &'static JNIStr {
    JNIStr::from_cstr(c).expect("valid ASCII JNI string literal")
}

pub(crate) fn msig(sig: &str) -> RuntimeMethodSignature {
    RuntimeMethodSignature::from_str(sig).expect("valid static JNI method signature")
}

pub(crate) fn fsig(sig: &str) -> RuntimeFieldSignature {
    RuntimeFieldSignature::from_str(sig).expect("valid static JNI field signature")
}

fn internal_to_binary_name(internal: &str) -> String {
    internal.replace('/', ".")
}

fn collect_candidate_class_loaders<'local>(env: &mut Env<'local>) -> Result<Vec<JObject<'local>>> {
    let mut loaders = Vec::new();

    let system_loader = env
        .call_static_method(
            jstr(c"java/lang/ClassLoader"),
            jstr(c"getSystemClassLoader"),
            msig("()Ljava/lang/ClassLoader;").method_signature(),
            &[],
        )
        .and_then(|v| v.l())
        .map_err(|e| map_local_jni_error(env, e))?;
    push_loader_chain(env, &mut loaders, system_loader)?;

    let current_thread = env
        .call_static_method(
            jstr(c"java/lang/Thread"),
            jstr(c"currentThread"),
            msig("()Ljava/lang/Thread;").method_signature(),
            &[],
        )
        .and_then(|v| v.l())
        .map_err(|e| map_local_jni_error(env, e))?;

    let current_ccl = env
        .call_method(
            &current_thread,
            jstr(c"getContextClassLoader"),
            msig("()Ljava/lang/ClassLoader;").method_signature(),
            &[],
        )
        .and_then(|v| v.l())
        .map_err(|e| map_local_jni_error(env, e))?;
    push_loader_chain(env, &mut loaders, current_ccl)?;

    let mut group = env
        .call_method(
            &current_thread,
            jstr(c"getThreadGroup"),
            msig("()Ljava/lang/ThreadGroup;").method_signature(),
            &[],
        )
        .and_then(|v| v.l())
        .map_err(|e| map_local_jni_error(env, e))?;
    env.delete_local_ref(current_thread);

    if group.is_null() {
        env.delete_local_ref(group);
        return Ok(loaders);
    }

    for _ in 0..32 {
        let parent = env
            .call_method(
                &group,
                jstr(c"getParent"),
                msig("()Ljava/lang/ThreadGroup;").method_signature(),
                &[],
            )
            .and_then(|v| v.l())
            .map_err(|e| map_local_jni_error(env, e))?;
        if parent.is_null() {
            env.delete_local_ref(parent);
            break;
        }
        env.delete_local_ref(group);
        group = parent;
    }

    let active = env
        .call_method(
            &group,
            jstr(c"activeCount"),
            msig("()I").method_signature(),
            &[],
        )
        .and_then(|v| v.i())
        .map_err(|e| map_local_jni_error(env, e))?;

    let thread_class = env
        .find_class(jstr(c"java/lang/Thread"))
        .map_err(|e| map_local_jni_error(env, e))?;

    let mut capacity = (active.max(8) as usize).saturating_mul(2).min(4096);
    let mut threads_array: Option<JObjectArray<'local, JObject<'local>>> = None;
    let mut copied = 0usize;

    for _ in 0..6 {
        if let Some(prev) = threads_array.take() {
            env.delete_local_ref(prev);
        }
        let array = env
            .new_object_array(capacity as i32, &thread_class, JObject::null())
            .map_err(|e| map_local_jni_error(env, e))?;
        let count = env
            .call_method(
                &group,
                jstr(c"enumerate"),
                msig("([Ljava/lang/Thread;Z)I").method_signature(),
                &[(&array).into(), true.into()],
            )
            .and_then(|v| v.i())
            .map_err(|e| map_local_jni_error(env, e))?;
        copied = count.max(0) as usize;
        threads_array = Some(array);
        if copied < capacity || capacity >= 4096 {
            break;
        }
        capacity = capacity.saturating_mul(2).min(4096);
    }

    env.delete_local_ref(thread_class);
    env.delete_local_ref(group);

    if let Some(array) = threads_array {
        for i in 0..copied {
            let thread = array
                .get_element(env, i)
                .map_err(|e| map_local_jni_error(env, e))?;
            if thread.is_null() {
                env.delete_local_ref(thread);
                continue;
            }
            let ccl = env
                .call_method(
                    &thread,
                    jstr(c"getContextClassLoader"),
                    msig("()Ljava/lang/ClassLoader;").method_signature(),
                    &[],
                )
                .and_then(|v| v.l())
                .map_err(|e| map_local_jni_error(env, e))?;
            env.delete_local_ref(thread);
            push_loader_chain(env, &mut loaders, ccl)?;
        }
        env.delete_local_ref(array);
    }

    Ok(loaders)
}

fn push_loader_chain<'local>(
    env: &mut Env<'local>,
    loaders: &mut Vec<JObject<'local>>,
    mut current: JObject<'local>,
) -> Result<()> {
    for _ in 0..32 {
        if current.is_null() {
            env.delete_local_ref(current);
            break;
        }
        let mut already_present = false;
        for known in loaders.iter() {
            if env
                .is_same_object(known, &current)
                .map_err(|e| map_local_jni_error(env, e))?
            {
                already_present = true;
                break;
            }
        }
        if already_present {
            env.delete_local_ref(current);
            break;
        }
        let parent = env
            .call_method(
                &current,
                jstr(c"getParent"),
                msig("()Ljava/lang/ClassLoader;").method_signature(),
                &[],
            )
            .and_then(|v| v.l())
            .map_err(|e| map_local_jni_error(env, e))?;
        loaders.push(current);
        current = parent;
    }
    Ok(())
}

fn find_loaded_class<'local>(
    env: &mut Env<'local>,
    loader: &JObject<'local>,
    binary_name: &str,
) -> Result<Option<JClass<'local>>> {
    let jname = env
        .new_string(binary_name)
        .map_err(|e| map_local_jni_error(env, e))?;
    let outcome = env.call_method(
        loader,
        jstr(c"findLoadedClass"),
        msig("(Ljava/lang/String;)Ljava/lang/Class;").method_signature(),
        &[(&jname).into()],
    );
    env.delete_local_ref(jname);

    let obj = outcome
        .and_then(|v| v.l())
        .map_err(|e| map_local_jni_error(env, e))?;
    if obj.is_null() {
        env.delete_local_ref(obj);
        return Ok(None);
    }
    env.cast_local::<JClass>(obj)
        .map(Some)
        .map_err(|e| map_local_jni_error(env, e))
}

fn has_class<'local>(
    env: &mut Env<'local>,
    loader: &JObject<'local>,
    binary_name: &str,
) -> Result<bool> {
    match try_load_class(env, loader, binary_name)? {
        Some(cls) => {
            env.delete_local_ref(cls);
            Ok(true)
        }
        None => Ok(false),
    }
}

fn try_load_class<'local>(
    env: &mut Env<'local>,
    loader: &JObject<'local>,
    binary_name: &str,
) -> Result<Option<JClass<'local>>> {
    let jname = env
        .new_string(binary_name)
        .map_err(|e| map_local_jni_error(env, e))?;
    let outcome = env.call_static_method(
        jstr(c"java/lang/Class"),
        jstr(c"forName"),
        msig("(Ljava/lang/String;ZLjava/lang/ClassLoader;)Ljava/lang/Class;").method_signature(),
        &[(&jname).into(), false.into(), loader.into()],
    );
    env.delete_local_ref(jname);

    match outcome {
        Ok(val) => {
            let obj = val.l().map_err(|e| map_local_jni_error(env, e))?;
            Ok(Some(unsafe { JClass::from_raw(env, obj.into_raw()) }))
        }
        Err(jni::errors::Error::JavaException) => {
            let Some(throwable) = env.exception_occurred() else {
                return Err(BridgeError::Jvm {
                    message: "JNI reported JavaException with no pending throwable".to_owned(),
                });
            };
            env.exception_clear();
            let is_absent = env
                .is_instance_of(&throwable, jstr(c"java/lang/ClassNotFoundException"))
                .unwrap_or(false)
                || env
                    .is_instance_of(&throwable, jstr(c"java/lang/NoClassDefFoundError"))
                    .unwrap_or(false);
            if env.exception_check() {
                env.exception_clear();
            }
            if is_absent {
                env.delete_local_ref(throwable);
                Ok(None)
            } else {
                let (class, message) = describe_throwable(env, &throwable);
                env.delete_local_ref(throwable);
                Err(BridgeError::Java { class, message })
            }
        }
        Err(other) => Err(map_local_jni_error(env, other)),
    }
}

/// Reads `Loader.MC_VERSION` from a legacy FML `Loader` already loaded by `loader`
/// (`findLoadedClass` never defines a second copy from the system classpath).
fn read_legacy_forge_version<'local>(
    env: &mut Env<'local>,
    loader: &JObject<'local>,
) -> Result<Option<String>> {
    for name in LEGACY_FORGE_LOADERS {
        let Some(class) = find_loaded_class(env, loader, name)? else {
            continue;
        };
        let version = env
            .get_static_field(
                &class,
                jstr(c"MC_VERSION"),
                fsig("Ljava/lang/String;").field_signature(),
            )
            .and_then(|value| value.l())
            .and_then(|value| env.cast_local::<JString>(value))
            .and_then(|value| {
                let version = (!value.is_null())
                    .then(|| value.try_to_string(env))
                    .transpose();
                env.delete_local_ref(value);
                version
            })
            .map_err(|e| map_local_jni_error(env, e));
        env.delete_local_ref(class);
        if let Some(version) = version? {
            return Ok(Some(version));
        }
    }
    Ok(None)
}

/// Versions whose mapped `minecraft.client` class is loaded and declares the mapped static
/// `get_instance`. Runtime names differ per version, except legacy Forge (SRG), which
/// `read_legacy_forge_version` identifies first.
fn fingerprint_versions<'local>(
    env: &mut Env<'local>,
    loaders: &[JObject<'local>],
) -> Result<Vec<String>> {
    let dataset = dataset()?;
    let client_id: ClassId = PROOF_CLIENT_SYMBOL.parse().expect("valid class identifier");
    let instance_id: MethodId = PROOF_INSTANCE_SYMBOL
        .parse()
        .expect("valid method identifier");
    let mut versions: Vec<String> = Vec::new();
    for configuration in &dataset.configurations {
        let version = &configuration.minecraft_version;
        if versions.contains(version) {
            continue;
        }
        let Ok(selection) = dataset.select(version, configuration.launcher, configuration.loader)
        else {
            continue;
        };
        let (Ok(client), Ok(instance)) =
            (selection.class(&client_id), selection.method(&instance_id))
        else {
            continue;
        };
        let binary = internal_to_binary_name(client.runtime_name);
        for loader in loaders {
            let Some(class) = find_loaded_class(env, loader, &binary)? else {
                continue;
            };
            let matches =
                declares_static_getter(env, &class, instance.runtime_name, &instance.descriptor);
            env.delete_local_ref(class);
            if matches? {
                versions.push(version.clone());
                break;
            }
        }
    }
    Ok(versions)
}

/// Whether `class` declares a static no-argument method `name` returning the class named by
/// `descriptor` (`()L<name>;`). Uses reflection so a wrong candidate is never initialized.
fn declares_static_getter(
    env: &mut Env<'_>,
    class: &JClass<'_>,
    name: &str,
    descriptor: &str,
) -> Result<bool> {
    let Some(returned) = descriptor
        .strip_prefix("()L")
        .and_then(|rest| rest.strip_suffix(';'))
    else {
        return Ok(false);
    };
    let result = env.with_local_frame(8, |env| -> jni::errors::Result<bool> {
        let jname = env.new_string(name)?;
        let params = env.new_object_array(0, jstr(c"java/lang/Class"), JObject::null())?;
        let method = env
            .call_method(
                class,
                jstr(c"getDeclaredMethod"),
                msig("(Ljava/lang/String;[Ljava/lang/Class;)Ljava/lang/reflect/Method;")
                    .method_signature(),
                &[(&jname).into(), (&params).into()],
            )?
            .l()?;
        let modifiers = env
            .call_method(
                &method,
                jstr(c"getModifiers"),
                msig("()I").method_signature(),
                &[],
            )?
            .i()?;
        let return_type = env
            .call_method(
                &method,
                jstr(c"getReturnType"),
                msig("()Ljava/lang/Class;").method_signature(),
                &[],
            )?
            .l()?;
        let return_name = env
            .cast_local::<JClass>(return_type)?
            .get_name(env)?
            .try_to_string(env)?;
        const STATIC: i32 = 0x0008; // java.lang.reflect.Modifier.STATIC
        Ok(modifiers & STATIC != 0 && return_name == internal_to_binary_name(returned))
    });
    match result {
        Ok(matches) => Ok(matches),
        // NoSuchMethodException or a linkage failure: not this candidate's client class.
        Err(jni::errors::Error::JavaException) => {
            env.exception_clear();
            Ok(false)
        }
        Err(error) => Err(map_local_jni_error(env, error)),
    }
}

fn read_version_id(env: &mut Env<'_>, loader: &JObject<'_>) -> Result<Option<String>> {
    let resource_name = env
        .new_string(VERSION_RESOURCE)
        .map_err(|e| map_local_jni_error(env, e))?;
    let stream_res = env.call_method(
        loader,
        jstr(c"getResourceAsStream"),
        msig("(Ljava/lang/String;)Ljava/io/InputStream;").method_signature(),
        &[(&resource_name).into()],
    );
    env.delete_local_ref(resource_name);

    let stream = stream_res
        .and_then(|v| v.l())
        .map_err(|e| map_local_jni_error(env, e))?;
    if stream.is_null() {
        env.delete_local_ref(stream);
        return Ok(None);
    }

    let read_result = read_stream_bounded(env, &stream);

    // Always close the Java InputStream without masking a prior error.
    let close_res = env.call_method(&stream, jstr(c"close"), msig("()V").method_signature(), &[]);
    if close_res.is_err() && env.exception_check() {
        env.exception_clear();
    }
    env.delete_local_ref(stream);

    let bytes = read_result?;
    parse_version_id(&bytes)
        .map(Some)
        .map_err(|reason| BridgeError::UnsupportedEnvironment {
            detected: None,
            reason: format!("invalid {VERSION_RESOURCE}: {reason}"),
        })
}

/// Reads `stream` up to `MAX_VERSION_JSON_BYTES`, failing when it holds more.
fn read_stream_bounded(env: &mut Env<'_>, stream: &JObject<'_>) -> Result<Vec<u8>> {
    // One byte past the cap tells a full-size file from an oversized one.
    const LIMIT: i32 = MAX_VERSION_JSON_BYTES as i32 + 1;
    let bytes = env
        .call_method(
            stream,
            jstr(c"readNBytes"),
            msig("(I)[B").method_signature(),
            &[LIMIT.into()],
        )
        .and_then(|value| value.l())
        .and_then(|value| env.cast_local::<JByteArray>(value))
        .and_then(|value| {
            let bytes = env.convert_byte_array(&value);
            env.delete_local_ref(value);
            bytes
        })
        .map_err(|e| map_local_jni_error(env, e))?;
    if bytes.len() > MAX_VERSION_JSON_BYTES {
        return Err(BridgeError::UnsupportedEnvironment {
            detected: None,
            reason: format!("{VERSION_RESOURCE} exceeds {MAX_VERSION_JSON_BYTES} bytes"),
        });
    }
    Ok(bytes)
}

pub(crate) fn map_local_jni_error(env: &mut Env<'_>, error: jni::errors::Error) -> BridgeError {
    if let Some(throwable) = env.exception_occurred() {
        env.exception_clear();
        let (class, message) = describe_throwable(env, &throwable);
        env.delete_local_ref(throwable);
        return BridgeError::Java { class, message };
    }
    BridgeError::Jvm {
        message: error.to_string(),
    }
}

/// Extracts the top-level non-empty `"id"` string from `version.json`.
fn parse_version_id(bytes: &[u8]) -> std::result::Result<String, String> {
    let json: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    match json.get("id") {
        Some(serde_json::Value::String(id)) if !id.is_empty() => Ok(id.clone()),
        Some(_) => Err("\"id\" field must be a non-empty string".to_owned()),
        None => Err("missing \"id\" field".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_1_21_and_1_21_11_version_json() {
        let v121 = br#"{
            "id": "1.21",
            "name": "1.21",
            "world_version": 3953,
            "series_id": "main",
            "protocol_version": 767,
            "pack_version": { "resource": 34, "data": 48, "id": "nested-ignored" },
            "build_time": "2024-06-13T08:21:21+00:00",
            "java_component": "java-runtime-delta",
            "java_version": 21,
            "stable": true,
            "use_editor": false
        }"#;
        assert_eq!(parse_version_id(v121).unwrap(), "1.21");

        let v12111 = br#"{
            "pack_version": { "id": "wrong", "nested": [1, -2.5e+1, null, true, false] },
            "id": "1.21.11",
            "name": "1.21.11"
        }"#;
        assert_eq!(parse_version_id(v12111).unwrap(), "1.21.11");

        // Escaped string in id.
        assert_eq!(parse_version_id(br#"{"id":"1.\u00321"}"#).unwrap(), "1.21");
    }

    #[test]
    fn rejects_invalid_version_json() {
        assert!(parse_version_id(b"").is_err());
        assert!(parse_version_id(b"[]").is_err());
        assert!(parse_version_id(b"{}").is_err());
        assert!(parse_version_id(br#"{"id": ""}"#).is_err());
        assert!(parse_version_id(br#"{"id": 121}"#).is_err());
        assert!(parse_version_id(br#"{"nested": {"id": "1.21"}}"#).is_err());
        assert!(parse_version_id(br#"{"id": "1.21"} trailing"#).is_err());
        assert!(parse_version_id(br#"{"id": "1.21\n"}"#).is_ok());
        assert!(parse_version_id(b"{\"id\": \"1.21\n\"}").is_err());
    }

    #[test]
    fn resolves_all_matrix_configurations_and_alias() {
        let matrix = [
            (
                "1.21",
                false,
                false,
                false,
                Launcher::Standard,
                Loader::None,
                "fgo",
            ),
            (
                "1.21.0",
                false,
                false,
                false,
                Launcher::Standard,
                Loader::None,
                "fgo",
            ),
            (
                "1.21",
                false,
                true,
                false,
                Launcher::Standard,
                Loader::Fabric,
                "net/minecraft/class_310",
            ),
            (
                "1.21",
                false,
                false,
                true,
                Launcher::Standard,
                Loader::Forge,
                "net/minecraft/client/Minecraft",
            ),
            (
                "1.21",
                true,
                false,
                false,
                Launcher::Lunar,
                Loader::None,
                "net/minecraft/client/Minecraft",
            ),
            (
                "1.21",
                true,
                true,
                false,
                Launcher::Lunar,
                Loader::Fabric,
                "net/minecraft/class_310",
            ),
            (
                "1.21.11",
                false,
                false,
                false,
                Launcher::Standard,
                Loader::None,
                "gfj",
            ),
            (
                "1.21.11",
                false,
                true,
                false,
                Launcher::Standard,
                Loader::Fabric,
                "net/minecraft/class_310",
            ),
            (
                "1.21.11",
                false,
                false,
                true,
                Launcher::Standard,
                Loader::Forge,
                "net/minecraft/client/Minecraft",
            ),
            (
                "1.21.11",
                true,
                false,
                false,
                Launcher::Lunar,
                Loader::None,
                "net/minecraft/client/Minecraft",
            ),
            (
                "1.21.11",
                true,
                true,
                false,
                Launcher::Lunar,
                Loader::Fabric,
                "net/minecraft/class_310",
            ),
            // Legacy: obfuscated Vanilla, SRG Forge, MCP Lunar.
            (
                "1.7.10",
                false,
                false,
                false,
                Launcher::Standard,
                Loader::None,
                "bao",
            ),
            (
                "1.7.10",
                false,
                false,
                true,
                Launcher::Standard,
                Loader::Forge,
                "net/minecraft/client/Minecraft",
            ),
            (
                "1.8",
                false,
                false,
                false,
                Launcher::Standard,
                Loader::None,
                "bsu",
            ),
            (
                "1.8",
                false,
                false,
                true,
                Launcher::Standard,
                Loader::Forge,
                "net/minecraft/client/Minecraft",
            ),
            (
                "1.8.9",
                false,
                false,
                false,
                Launcher::Standard,
                Loader::None,
                "ave",
            ),
            (
                "1.8.9",
                false,
                false,
                true,
                Launcher::Standard,
                Loader::Forge,
                "net/minecraft/client/Minecraft",
            ),
            (
                "1.8.9",
                true,
                false,
                false,
                Launcher::Lunar,
                Loader::None,
                "net/minecraft/client/Minecraft",
            ),
        ];

        let client_id: ClassId = PROOF_CLIENT_SYMBOL.parse().unwrap();
        for (raw_v, lunar, fabric, forge, launcher, loader, expected_client) in matrix {
            let report = ProbeReport {
                lunar,
                fabric,
                forge,
                versions: vec![raw_v.to_owned()],
                ..ProbeReport::default()
            };
            let (raw, env, selection) = resolve_detected_environment(&report).unwrap();
            assert_eq!(raw, raw_v);
            let canonical = if raw_v == "1.21.0" { "1.21" } else { raw_v };
            assert_eq!(
                env,
                Environment {
                    minecraft_version: canonical.to_owned(),
                    launcher,
                    loader,
                }
            );
            assert_eq!(
                selection.class(&client_id).unwrap().runtime_name,
                expected_client
            );
        }
    }

    #[test]
    fn rejects_unsupported_and_ambiguous_probe_reports() {
        // Lunar + Forge (every version).
        for version in ["1.21", "1.21.11", "1.8.9"] {
            let err = resolve_detected_environment(&ProbeReport {
                lunar: true,
                forge: true,
                versions: vec![version.to_owned()],
                ..ProbeReport::default()
            })
            .unwrap_err();
            assert!(matches!(
                err,
                BridgeError::UnsupportedEnvironment {
                    detected: Some(Environment {
                        ref minecraft_version,
                        launcher: Launcher::Lunar,
                        loader: Loader::Forge,
                    }),
                    ..
                } if minecraft_version == version
            ));
        }

        // Unsupported Minecraft versions (exact matching, no fallback).
        for version in [
            "1.21.1",
            "1.21.4",
            "1.21-pre1",
            "24w14a",
            "26.1",
            " 1.21",
            "01.21",
            "1.8.8",
            "1.8.0",
            "1.7.2",
        ] {
            let err = resolve_detected_environment(&ProbeReport {
                versions: vec![version.to_owned()],
                ..ProbeReport::default()
            })
            .unwrap_err();
            assert!(matches!(
                err,
                BridgeError::UnsupportedEnvironment {
                    detected: Some(Environment { ref minecraft_version, .. }),
                    ..
                } if minecraft_version == version
            ));
        }

        // Fabric is not targeted before 1.21.
        let err = resolve_detected_environment(&ProbeReport {
            fabric: true,
            versions: vec!["1.8.9".to_owned()],
            legacy: true,
            ..ProbeReport::default()
        })
        .unwrap_err();
        assert!(matches!(
            err,
            BridgeError::UnsupportedEnvironment {
                detected: Some(Environment {
                    loader: Loader::Fabric,
                    ..
                }),
                ..
            }
        ));

        // Ambiguous loader (Fabric + Forge).
        let err = resolve_detected_environment(&ProbeReport {
            fabric: true,
            forge: true,
            versions: vec!["1.21".to_owned()],
            ..ProbeReport::default()
        })
        .unwrap_err();
        assert!(matches!(
            err,
            BridgeError::UnsupportedEnvironment { detected: None, ref reason }
            if reason.contains("ambiguous")
        ));

        // Unsupported loaders (Quilt even with Fabric compat, NeoForge).
        let err = resolve_detected_environment(&ProbeReport {
            fabric: true,
            quilt: true,
            versions: vec!["1.21".to_owned()],
            ..ProbeReport::default()
        })
        .unwrap_err();
        assert!(matches!(
            err,
            BridgeError::UnsupportedEnvironment { detected: None, ref reason }
            if reason.contains("Quilt")
        ));

        let err = resolve_detected_environment(&ProbeReport {
            neoforge: true,
            versions: vec!["1.21".to_owned()],
            ..ProbeReport::default()
        })
        .unwrap_err();
        assert!(matches!(
            err,
            BridgeError::UnsupportedEnvironment { detected: None, ref reason }
            if reason.contains("NeoForge")
        ));

        // Missing version.json.
        let err = resolve_detected_environment(&ProbeReport::default()).unwrap_err();
        assert!(matches!(
            err,
            BridgeError::UnsupportedEnvironment { detected: None, .. }
        ));

        // Conflicting versions across classloaders.
        let err = resolve_detected_environment(&ProbeReport {
            versions: vec!["1.21".to_owned(), "1.21.11".to_owned()],
            ..ProbeReport::default()
        })
        .unwrap_err();
        assert!(matches!(
            err,
            BridgeError::UnsupportedEnvironment { detected: None, ref reason }
            if reason.contains("ambiguous") && reason.contains("1.21") && reason.contains("1.21.11")
        ));
    }
}
