use crate::{BridgeError, Result, session::describe_throwable};
use jvm_link::jni::{
    self, Env,
    objects::{JByteArray, JClass, JObject, JObjectArray},
    refs::Global,
    signature::{RuntimeFieldSignature, RuntimeMethodSignature},
    strings::JNIStr,
};
use mc_mappings::{ClassId, Dataset, Launcher, Loader, ResolveError, Selection};
use std::{ffi::CStr, fmt, sync::OnceLock};

/// Detected Minecraft runtime environment, as selected in `mc-mappings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    pub minecraft_version: String,
    pub launcher: Launcher,
    pub loader: Loader,
}

impl fmt::Display for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Minecraft {} (launcher: {}, loader: {})",
            self.minecraft_version,
            self.launcher.as_str(),
            self.loader.as_str()
        )
    }
}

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
const PROOF_CLIENT_SYMBOL: &str = "minecraft.client";
const VERSION_RESOURCE: &str = "version.json";
const MAX_VERSION_JSON_BYTES: usize = 64 * 1024;
const MAX_JSON_DEPTH: usize = 64;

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
                reason: "could not find Minecraft version.json resource on any classloader"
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
    // version.json from one unrelated classloader with a class from another).
    let loader_version = read_version_id(env, &game_loader)?;
    if loader_version.as_deref() != Some(raw_version.as_str()) {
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

    let read_result = read_stream_bounded(env, &stream, MAX_VERSION_JSON_BYTES);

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

fn read_stream_bounded(
    env: &mut Env<'_>,
    stream: &JObject<'_>,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    const CHUNK: usize = 4096;
    let jbuf: JByteArray<'_> = env
        .new_byte_array(CHUNK)
        .map_err(|e| map_local_jni_error(env, e))?;
    let mut raw = [0i8; CHUNK];
    let mut out = Vec::new();
    let mut zero_reads = 0usize;

    loop {
        let read = env
            .call_method(
                stream,
                jstr(c"read"),
                msig("([B)I").method_signature(),
                &[(&jbuf).into()],
            )
            .and_then(|v| v.i());
        let n = match read {
            Ok(n) if n < 0 => break,
            Ok(0) => {
                zero_reads += 1;
                if zero_reads > 64 {
                    env.delete_local_ref(jbuf);
                    return Err(BridgeError::UnsupportedEnvironment {
                        detected: None,
                        reason: format!("{VERSION_RESOURCE} stream stalled"),
                    });
                }
                continue;
            }
            Ok(n) => {
                zero_reads = 0;
                n as usize
            }
            Err(e) => {
                env.delete_local_ref(jbuf);
                return Err(map_local_jni_error(env, e));
            }
        };
        if out.len().saturating_add(n) > max_bytes {
            env.delete_local_ref(jbuf);
            return Err(BridgeError::UnsupportedEnvironment {
                detected: None,
                reason: format!("{VERSION_RESOURCE} exceeds {max_bytes} bytes"),
            });
        }
        if let Err(e) = jbuf.get_region(env, 0, &mut raw[..n]) {
            env.delete_local_ref(jbuf);
            return Err(map_local_jni_error(env, e));
        }
        out.extend(raw[..n].iter().map(|&b| b as u8));
    }

    env.delete_local_ref(jbuf);
    Ok(out)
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

/// Minimal RFC-8259 JSON object reader extracting the top-level `"id"` string from `version.json`.
/// Avoids adding external parser dependencies beyond `jvm-link` and `mc-mappings`.
fn parse_version_id(bytes: &[u8]) -> std::result::Result<String, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| format!("invalid UTF-8: {e}"))?;
    let mut parser = JsonCursor {
        bytes: text.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    parser.expect_byte(b'{')?;
    parser.skip_ws();

    let mut id: Option<String> = None;
    if parser.peek() != Some(b'}') {
        loop {
            parser.skip_ws();
            let key = parser.parse_string()?;
            parser.skip_ws();
            parser.expect_byte(b':')?;
            parser.skip_ws();
            if key == "id" {
                if id.is_some() {
                    return Err("duplicate \"id\" field".to_owned());
                }
                if parser.peek() != Some(b'"') {
                    return Err("\"id\" field must be a string".to_owned());
                }
                let value = parser.parse_string()?;
                if value.is_empty() {
                    return Err("\"id\" field must not be empty".to_owned());
                }
                id = Some(value);
            } else {
                parser.skip_value(0)?;
            }
            parser.skip_ws();
            match parser.peek() {
                Some(b',') => {
                    parser.pos += 1;
                }
                Some(b'}') => break,
                _ => return Err("expected ',' or '}' in root object".to_owned()),
            }
        }
    }
    parser.expect_byte(b'}')?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err("trailing tokens after JSON object".to_owned());
    }
    id.ok_or_else(|| "missing \"id\" field".to_owned())
}

struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn expect_byte(&mut self, expected: u8) -> std::result::Result<(), String> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            _ => Err(format!("expected '{}'", expected as char)),
        }
    }

    fn parse_string(&mut self) -> std::result::Result<String, String> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self
                        .peek()
                        .ok_or_else(|| "unterminated escape sequence".to_owned())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            let ch = if (0xD800..=0xDBFF).contains(&code) {
                                if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                    return Err("unpaired UTF-16 high surrogate".to_owned());
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err("invalid UTF-16 low surrogate".to_owned());
                                }
                                let scalar = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                char::from_u32(scalar)
                                    .ok_or_else(|| "invalid Unicode scalar".to_owned())?
                            } else if (0xDC00..=0xDFFF).contains(&code) {
                                return Err("unpaired UTF-16 low surrogate".to_owned());
                            } else {
                                char::from_u32(code as u32)
                                    .ok_or_else(|| "invalid Unicode scalar".to_owned())?
                            };
                            out.push(ch);
                        }
                        _ => return Err("invalid JSON escape sequence".to_owned()),
                    }
                }
                0x00..=0x1F => return Err("unescaped control character in JSON string".to_owned()),
                _ => {
                    // Valid UTF-8 was verified up front; copy full UTF-8 char.
                    let rest = std::str::from_utf8(&self.bytes[self.pos..])
                        .map_err(|_| "invalid UTF-8 boundary".to_owned())?;
                    let ch = rest
                        .chars()
                        .next()
                        .ok_or_else(|| "unexpected EOF".to_owned())?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    fn parse_hex4(&mut self) -> std::result::Result<u16, String> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "truncated \\u escape".to_owned())?;
        let hex = std::str::from_utf8(slice).map_err(|_| "invalid \\u escape".to_owned())?;
        let val = u16::from_str_radix(hex, 16).map_err(|_| "invalid \\u hex digits".to_owned())?;
        self.pos += 4;
        Ok(val)
    }

    fn skip_value(&mut self, depth: usize) -> std::result::Result<(), String> {
        if depth >= MAX_JSON_DEPTH {
            return Err("JSON nesting too deep".to_owned());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                let _ = self.parse_string()?;
                Ok(())
            }
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_ws();
                    let _ = self.parse_string()?;
                    self.skip_ws();
                    self.expect_byte(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err("expected ',' or '}' in nested object".to_owned()),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err("expected ',' or ']' in array".to_owned()),
                    }
                }
            }
            Some(b't') => self.expect_literal(b"true"),
            Some(b'f') => self.expect_literal(b"false"),
            Some(b'n') => self.expect_literal(b"null"),
            Some(b'-' | b'0'..=b'9') => self.skip_number(),
            _ => Err("unexpected JSON token".to_owned()),
        }
    }

    fn expect_literal(&mut self, lit: &[u8]) -> std::result::Result<(), String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err("invalid JSON literal".to_owned())
        }
    }

    fn skip_number(&mut self) -> std::result::Result<(), String> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("invalid JSON number".to_owned()),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("invalid JSON fractional number".to_owned());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("invalid JSON exponent".to_owned());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(())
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
        assert!(parse_version_id(br#"{"id": "1.21", "id": "1.21"}"#).is_err());
        assert!(parse_version_id(br#"{"nested": {"id": "1.21"}}"#).is_err());
        assert!(parse_version_id(br#"{"id": "1.21"} trailing"#).is_err());
        assert!(parse_version_id(br#"{"id": "1.21\n"}"#).is_ok());
        assert!(parse_version_id(b"{\"id\": \"1.21\n\"}").is_err());
    }

    #[test]
    fn resolves_all_ten_matrix_configurations_and_alias() {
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
        // Lunar + Forge (both versions).
        for version in ["1.21", "1.21.11"] {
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
