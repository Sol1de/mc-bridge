use crate::{
    BridgeError, Result,
    runtime::{
        assets,
        backend::{Backend, map_jvm_error},
        hooks::registry::{InterceptKind, ObserveKind, SubEntry, native_observe},
        packets::state::native_intercept,
        probe::{fsig, jstr, load_class, map_local_jni_error, msig},
    },
};
use jvm_link::{
    JvmtiCapabilities, JvmtiSession,
    jni::{
        Env, NativeMethod, errors,
        objects::{JByteArray, JClass, JClassLoader, JObject, JString},
        refs::Global,
    },
};
use std::{
    ffi::CStr,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    thread,
};

const HOOKS_STATE: &CStr = c"java/lang/McBridgeHooks";
const TRANSFORM: &CStr = c"jdk/internal/org/objectweb/asm/commons/BridgeTransform";
const TRANSFORM_ADVICE: &CStr =
    c"jdk/internal/org/objectweb/asm/commons/BridgeTransform$HookAdvice";
const TRANSFORM_SPEC: &CStr = c"jdk/internal/org/objectweb/asm/commons/BridgeTransform$Spec";
const DISABLE_TIMEOUT_MS: i64 = 5000;

static REGISTRY: LazyLock<Mutex<ClassRegistry>> = LazyLock::new(Mutex::default);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum HookKey {
    TimingTick,
    TimingFov,
    Observe(ObserveKind),
    Intercept(InterceptKind),
    FrameTickGuard,
}

pub(crate) struct HookBinding {
    pub(crate) key: HookKey,
    pub(crate) method_name: String,
    pub(crate) method_desc: String,
    pub(crate) extra1: String,
    pub(crate) extra2: String,
    pub(crate) generation: i64,
    pub(crate) timing_owners: usize,
    pub(crate) subs: Vec<Arc<SubEntry>>,
}

impl HookBinding {
    pub(crate) fn is_active(&self) -> bool {
        self.timing_owners > 0 || self.subs.iter().any(|s| s.is_active())
    }

    fn spec_string(&self) -> String {
        let kind_code = match self.key {
            HookKey::TimingTick => 0,
            HookKey::TimingFov => 1,
            HookKey::Observe(k) => k.transform_kind(),
            HookKey::Intercept(_) => 5,
            HookKey::FrameTickGuard => 6,
        };
        format!(
            "{kind_code}\n{}\n{}\n{}\n{}\n{}",
            self.method_name, self.method_desc, self.generation, self.extra1, self.extra2
        )
    }
}

pub(crate) struct ClassEntry {
    pub(crate) class: Global<JClass<'static>>,
    runtime_name: String,
    original: Vec<u8>,
    pub(crate) bindings: Vec<HookBinding>,
}

#[derive(Default)]
pub(crate) struct ClassRegistry {
    native_users: usize,
    native_enabled: bool,
    pub(crate) classes: Vec<ClassEntry>,
}

impl ClassRegistry {
    fn is_idle(&self) -> bool {
        self.native_users == 0 && self.classes.is_empty()
    }

    /// Hands the hooks back to other copies once this copy holds nothing. Best effort: a failed
    /// release only keeps other copies out until this copy's next release.
    fn release_owner_if_idle(&self, env: &mut Env<'_>) {
        if self.is_idle() {
            let _ = claim_hooks(env, false);
        }
    }

    fn find_class_index(&self, env: &mut Env<'_>, owner: &JClass<'_>) -> Result<Option<usize>> {
        for (idx, entry) in self.classes.iter().enumerate() {
            if env
                .is_same_object(&entry.class, owner)
                .map_err(|e| map_local_jni_error(env, e))?
            {
                return Ok(Some(idx));
            }
        }
        Ok(None)
    }

    pub(crate) fn acquire_native_user(&mut self, env: &mut Env<'_>) -> Result<()> {
        check_owner(env)?;
        let enabled = (|| {
            if self.native_users > 0 && self.native_enabled {
                return Ok(());
            }
            let hooks_cls = bootstrap_class(env, HOOKS_STATE, assets::MC_BRIDGE_HOOKS)?;
            if self.native_users == 0 {
                let observe = unsafe {
                    NativeMethod::from_raw_parts(
                        jstr(c"nativeObserve"),
                        jstr(c"(JIF)V"),
                        native_observe as *mut _,
                    )
                };
                let intercept = unsafe {
                    NativeMethod::from_raw_parts(
                        jstr(c"nativeIntercept"),
                        jstr(c"(JILjava/lang/Object;Ljava/lang/Object;)I"),
                        native_intercept as *mut _,
                    )
                };
                unsafe { env.register_native_methods(&hooks_cls, &[observe, intercept]) }
                    .map_err(|e| map_local_jni_error(env, e))?;
            }
            if let Err(err) = env
                .call_static_method(
                    &hooks_cls,
                    jstr(c"enable"),
                    msig("()V").method_signature(),
                    &[],
                )
                .map_err(|e| map_local_jni_error(env, e))
            {
                if self.native_users == 0 {
                    let _ = env.unregister_native_methods(&hooks_cls);
                }
                env.delete_local_ref(hooks_cls);
                return Err(err);
            }
            env.delete_local_ref(hooks_cls);
            self.native_enabled = true;
            Ok(())
        })();
        if enabled.is_err() {
            self.release_owner_if_idle(env);
        }
        enabled?;
        self.native_users += 1;
        Ok(())
    }

    pub(crate) fn release_native_user(&mut self, env: &mut Env<'_>) -> Result<()> {
        if self.native_users == 0 {
            return Ok(());
        }
        if self.native_users == 1 {
            let hooks_cls = bootstrap_class(env, HOOKS_STATE, assets::MC_BRIDGE_HOOKS)?;
            self.native_enabled = false;
            let idle = env
                .call_static_method(
                    &hooks_cls,
                    jstr(c"disableAndWait"),
                    msig("(J)Z").method_signature(),
                    &[DISABLE_TIMEOUT_MS.into()],
                )
                .and_then(|v| v.z())
                .map_err(|e| map_local_jni_error(env, e))?;
            if !idle {
                env.delete_local_ref(hooks_cls);
                return Err(BridgeError::Jvm {
                    message: "timed out waiting for native hook callbacks to exit".into(),
                });
            }
            let unreg = env
                .unregister_native_methods(&hooks_cls)
                .map_err(|e| map_local_jni_error(env, e));
            env.delete_local_ref(hooks_cls);
            unreg?;
        }
        self.native_users -= 1;
        self.release_owner_if_idle(env);
        Ok(())
    }

    pub(crate) fn apply_class(
        &mut self,
        backend: &Backend,
        env: &mut Env<'_>,
        idx: usize,
        owner: &JClass<'_>,
    ) -> Result<bool> {
        let specs: Vec<String> = self.classes[idx]
            .bindings
            .iter()
            .filter(|b| b.is_active())
            .map(HookBinding::spec_string)
            .collect();
        check_owner(env)?;

        if specs.is_empty() {
            let mut jvmti = open_jvmti(backend)?;
            // Restore through the identity hook rather than a bare retransform: without an
            // enabled ClassFileLoadHook, HotSpot drops the cached original bytes, and the next
            // capture reconstitutes the redefined class, which intermittently gave bytes that
            // failed verification, failed to parse or changed before installation.
            let res = capture(
                &mut jvmti,
                owner,
                &self.classes[idx].runtime_name,
                "hook restore",
            );
            let close_res = jvmti.close().map_err(map_jvm_error);
            res?;
            close_res?;
            let removed = self.classes.swap_remove(idx);
            drop(removed.class);
            self.release_owner_if_idle(env);
            return Ok(true);
        }

        let mut jvmti = open_jvmti(backend)?;
        let res = (|| {
            let replacement = rewrite_bytes(env, &self.classes[idx].original, &specs)?;
            replace(
                &mut jvmti,
                owner,
                &self.classes[idx].runtime_name,
                &self.classes[idx].original,
                replacement,
            )
        })();
        let close_res = jvmti.close().map_err(map_jvm_error);
        res?;
        close_res?;
        Ok(false)
    }

    pub(crate) fn ensure_class_entry(
        &mut self,
        backend: &Backend,
        env: &mut Env<'_>,
        owner: &JClass<'_>,
        runtime_name: &str,
    ) -> Result<(usize, bool)> {
        if let Some(idx) = self.find_class_index(env, owner)? {
            return Ok((idx, false));
        }
        // Claim ownership before retransforming so another copy's active hooks are never wiped.
        check_owner(env)?;
        let captured = (|| {
            let mut jvmti = open_jvmti(backend)?;
            let original = capture(&mut jvmti, owner, runtime_name, "hook capture");
            let close_res = jvmti.close().map_err(map_jvm_error);
            let original = original?;
            close_res?;
            let global = env
                .new_global_ref(owner)
                .map_err(|e| map_local_jni_error(env, e))?;
            Ok((original, global))
        })();
        let (original, global) = match captured {
            Ok(pair) => pair,
            Err(err) => {
                self.release_owner_if_idle(env);
                return Err(err);
            }
        };
        self.classes.push(ClassEntry {
            class: global,
            runtime_name: runtime_name.to_owned(),
            original,
            bindings: Vec::new(),
        });
        Ok((self.classes.len() - 1, true))
    }

    pub(crate) fn remove_subscription(
        &mut self,
        backend: &Backend,
        env: &mut Env<'_>,
        target: &Arc<SubEntry>,
    ) -> Result<()> {
        loop {
            let mut found = None;
            for (c_idx, entry) in self.classes.iter().enumerate() {
                for (b_idx, binding) in entry.bindings.iter().enumerate() {
                    if binding.subs.iter().any(|s| Arc::ptr_eq(s, target)) {
                        found = Some((c_idx, b_idx));
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            let Some((c_idx, b_idx)) = found else {
                return Ok(());
            };
            let other_active = self.classes[c_idx].bindings[b_idx]
                .subs
                .iter()
                .any(|s| !Arc::ptr_eq(s, target) && s.is_active());
            if other_active {
                self.classes[c_idx].bindings[b_idx]
                    .subs
                    .retain(|s| !Arc::ptr_eq(s, target));
                continue;
            }
            let owner = env
                .new_local_ref(&self.classes[c_idx].class)
                .map_err(|e| map_local_jni_error(env, e))?;
            let res = self.apply_class(backend, env, c_idx, &owner);
            env.delete_local_ref(owner);
            if !res? {
                for binding in &mut self.classes[c_idx].bindings {
                    binding.subs.retain(|s| !Arc::ptr_eq(s, target));
                }
                self.classes[c_idx].bindings.retain(HookBinding::is_active);
            }
        }
    }
}

pub(crate) fn lock_registry() -> MutexGuard<'static, ClassRegistry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// Distinct for each loaded copy of this library, since each copy has its own `REGISTRY`.
fn copy_token() -> i64 {
    std::ptr::addr_of!(REGISTRY) as i64
}

/// Claims (`owned`) or releases the game-wide hook classes for this copy; `false` when another
/// copy owns them. Java checks and writes under one lock, so two copies cannot both claim.
fn claim_hooks(env: &mut Env<'_>, owned: bool) -> Result<bool> {
    let class = bootstrap_class(env, HOOKS_STATE, assets::MC_BRIDGE_HOOKS)?;
    let result = env
        .call_static_method(
            &class,
            jstr(c"claim"),
            msig("(JZ)Z").method_signature(),
            &[copy_token().into(), owned.into()],
        )
        .and_then(|value| value.z())
        .map_err(|e| map_local_jni_error(env, e));
    env.delete_local_ref(class);
    result
}

/// Claims the hooks for this copy, failing when another mc-bridge copy in this game owns them:
/// its registry would overwrite this copy's rewritten classes and native entry points.
pub(crate) fn check_owner(env: &mut Env<'_>) -> Result<()> {
    match claim_hooks(env, true)? {
        true => Ok(()),
        false => Err(BridgeError::UnsupportedEnvironment {
            detected: None,
            reason: "another mc-bridge library in this game owns the hooks; disconnect it first"
                .into(),
        }),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn acquire_timing_binding(
    backend: &Backend,
    env: &mut Env<'_>,
    owner: &JClass<'_>,
    runtime_name: &str,
    key: HookKey,
    method_name: &str,
    method_desc: &str,
    extra1: &str,
    extra2: &str,
) -> Result<()> {
    let mut registry = lock_registry();
    let (c_idx, created) = registry.ensure_class_entry(backend, env, owner, runtime_name)?;
    if let Some(binding) = registry.classes[c_idx]
        .bindings
        .iter_mut()
        .find(|b| b.key == key)
    {
        let had_active = binding.is_active();
        binding.timing_owners += 1;
        if had_active {
            return Ok(());
        }
    } else {
        registry.classes[c_idx].bindings.push(HookBinding {
            key,
            method_name: method_name.to_owned(),
            method_desc: method_desc.to_owned(),
            extra1: extra1.to_owned(),
            extra2: extra2.to_owned(),
            generation: 0,
            timing_owners: 1,
            subs: Vec::new(),
        });
    }

    if let Err(err) = registry.apply_class(backend, env, c_idx, owner) {
        if created {
            let removed = registry.classes.swap_remove(c_idx);
            drop(removed.class);
            registry.release_owner_if_idle(env);
        } else if let Some(b) = registry.classes[c_idx]
            .bindings
            .iter_mut()
            .find(|b| b.key == key)
        {
            b.timing_owners = b.timing_owners.saturating_sub(1);
            if b.timing_owners == 0 && b.subs.is_empty() {
                registry.classes[c_idx]
                    .bindings
                    .retain(|b| b.timing_owners > 0 || !b.subs.is_empty());
            }
        }
        return Err(err);
    }
    Ok(())
}

pub(crate) fn release_timing_binding(
    backend: &Backend,
    env: &mut Env<'_>,
    owner: &JClass<'_>,
    key: HookKey,
) -> Result<()> {
    let mut registry = lock_registry();
    let Some(c_idx) = registry.find_class_index(env, owner)? else {
        return Ok(());
    };
    let Some(b_idx) = registry.classes[c_idx]
        .bindings
        .iter()
        .position(|b| b.key == key)
    else {
        return Ok(());
    };
    if registry.classes[c_idx].bindings[b_idx].timing_owners == 0 {
        return Ok(());
    }
    registry.classes[c_idx].bindings[b_idx].timing_owners -= 1;
    if registry.classes[c_idx].bindings[b_idx].is_active() {
        return Ok(());
    }
    match registry.apply_class(backend, env, c_idx, owner) {
        Ok(false) => {
            registry.classes[c_idx]
                .bindings
                .retain(HookBinding::is_active);
            Ok(())
        }
        Ok(true) => Ok(()),
        Err(err) => {
            if c_idx < registry.classes.len() && b_idx < registry.classes[c_idx].bindings.len() {
                registry.classes[c_idx].bindings[b_idx].timing_owners += 1;
            }
            Err(err)
        }
    }
}

fn rewrite_bytes(env: &mut Env<'_>, original: &[u8], specs: &[String]) -> Result<Vec<u8>> {
    // Nested classes first: reading BridgeTransform's build field links it, which needs them.
    // They carry no build field; BridgeTransform's check covers them.
    let (advice, _) = load_or_define(env, TRANSFORM_ADVICE, assets::BRIDGE_TRANSFORM_HOOK_ADVICE)?;
    let (spec_cls, _) = load_or_define(env, TRANSFORM_SPEC, assets::BRIDGE_TRANSFORM_SPEC)?;
    let transform = bootstrap_class(env, TRANSFORM, assets::BRIDGE_TRANSFORM)?;
    let result = (|| {
        let bytes = env.byte_array_from_slice(original)?;
        let spec_array = env.new_object_array(
            i32::try_from(specs.len()).map_err(|_| errors::Error::WrongJValueType("", ""))?,
            jstr(c"java/lang/String"),
            JObject::null(),
        )?;
        for (i, spec) in specs.iter().enumerate() {
            let s = env.new_string(spec)?;
            spec_array.set_element(env, i, &s)?;
            env.delete_local_ref(s);
        }
        let output = env
            .call_static_method(
                &transform,
                jstr(c"rewrite"),
                msig("([B[Ljava/lang/String;)[B").method_signature(),
                &[(&bytes).into(), (&spec_array).into()],
            )?
            .l()?;
        let output = env.cast_local::<JByteArray>(output)?;
        env.convert_byte_array(&output)
    })()
    .map_err(|e| map_local_jni_error(env, e));
    env.delete_local_ref(spec_cls);
    env.delete_local_ref(advice);
    env.delete_local_ref(transform);
    result
}

/// FNV-1a hash of every helper class defined in the bootstrap loader (stable across Rust versions).
static HELPERS_BUILD: LazyLock<String> = LazyLock::new(|| {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for bytes in [
        assets::MC_BRIDGE_HOOKS,
        assets::MC_BRIDGE_TIMING,
        assets::BRIDGE_TRANSFORM,
        assets::BRIDGE_TRANSFORM_HOOK_ADVICE,
        assets::BRIDGE_TRANSFORM_SPEC,
    ] {
        for &byte in bytes {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
});

/// Loads a top-level helper class, defining it on first use. The bootstrap loader never unloads
/// a class, so one left by an earlier build (re-injection after a rebuild) fails here instead of
/// running stale code.
pub(crate) fn bootstrap_class<'local>(
    env: &mut Env<'local>,
    name: &'static CStr,
    bytes: &[u8],
) -> Result<JClass<'local>> {
    let (class, defined) = load_or_define(env, name, bytes)?;
    let field = jstr(c"build");
    let sig = fsig("Ljava/lang/String;");
    let checked = if defined {
        env.new_string(HELPERS_BUILD.as_str())
            .and_then(|build| {
                let set =
                    env.set_static_field(&class, field, sig.field_signature(), (&build).into());
                env.delete_local_ref(build);
                set
            })
            .map_err(|error| map_local_jni_error(env, error))
    } else {
        let build = env
            .get_static_field(&class, field, sig.field_signature())
            .and_then(|value| value.l())
            .and_then(|value| env.cast_local::<JString>(value))
            .and_then(|value| {
                let build = (!value.is_null())
                    .then(|| value.try_to_string(env))
                    .transpose();
                env.delete_local_ref(value);
                build
            });
        match build {
            Ok(Some(build)) if build == *HELPERS_BUILD => Ok(()),
            _ => {
                // A missing field (a build from before this check) also lands here.
                env.exception_clear();
                Err(BridgeError::UnsupportedEnvironment {
                    detected: None,
                    reason: format!(
                        "{} from another mc-bridge build is loaded; restart the game",
                        name.to_string_lossy()
                    ),
                })
            }
        }
    };
    if let Err(error) = checked {
        env.delete_local_ref(class);
        return Err(error);
    }
    Ok(class)
}

/// Returns the bootstrap class `name`, defining it from `bytes` when absent (`true` if defined).
fn load_or_define<'local>(
    env: &mut Env<'local>,
    name: &'static CStr,
    bytes: &[u8],
) -> Result<(JClass<'local>, bool)> {
    let class = match load_class(
        env,
        &JObject::null(),
        name.to_str().expect("ASCII class name"),
    ) {
        Ok(class) => return Ok((class, false)),
        Err(jvm_link::Error::Operation(error)) => map_local_jni_error(env, error),
        Err(error) => map_jvm_error(error),
    };
    match class {
        BridgeError::Java { ref class, .. } if class == "java.lang.ClassNotFoundException" => {}
        error => return Err(error),
    }
    env.define_class(Some(jstr(name)), JClassLoader::null(), bytes)
        .map(|class| (class, true))
        .map_err(|error| map_local_jni_error(env, error))
}

/// Names the hook step in a JVMTI failure.
fn during(step: &str, error: jvm_link::Error) -> BridgeError {
    match map_jvm_error(error) {
        BridgeError::Jvm { message } => BridgeError::Jvm {
            message: format!("{step}: {message}"),
        },
        other => other,
    }
}

fn open_jvmti(backend: &Backend) -> Result<JvmtiSession<'_>> {
    let mut session = backend.jvmti_session()?;
    let mut caps = JvmtiCapabilities::default();
    caps.set_can_retransform_classes(true);
    session.open(&caps).map_err(map_jvm_error)?;
    Ok(session)
}

// Only the initiating thread explicitly retransforms this one class. Initial loads and
// retransforms initiated on other threads must never receive this class's replacement.
fn capture(
    session: &mut JvmtiSession<'_>,
    class: &JClass<'_>,
    name: &str,
    step: &str,
) -> Result<Vec<u8>> {
    let name = name.as_bytes().to_owned();
    let caller = thread::current().id();
    let original = Arc::new(Mutex::new(None));
    let captured = original.clone();
    session
        .enable_class_file_load_hook(move |event| {
            if event.redefining
                && caller == thread::current().id()
                && event.name.is_none_or(|value| value.to_bytes() == name)
            {
                let bytes = event.bytes.to_vec();
                *captured.lock().unwrap() = Some(bytes.clone());
                // A byte-identical replacement makes HotSpot cache the retransformation
                // baseline instead of recreating a different constant pool on each pass.
                return Some(bytes);
            }
            None
        })
        .map_err(map_jvm_error)?;
    let result = session
        .retransform_classes(&[class])
        .map_err(|e| during(step, e));
    session
        .disable_class_file_load_hook()
        .map_err(map_jvm_error)?;
    result?;
    original
        .lock()
        .unwrap()
        .take()
        .ok_or_else(|| BridgeError::Jvm {
            message: "JVMTI did not supply the hook class".into(),
        })
}

fn replace(
    session: &mut JvmtiSession<'_>,
    class: &JClass<'_>,
    name: &str,
    original: &[u8],
    replacement: Vec<u8>,
) -> Result<()> {
    let name = name.as_bytes().to_owned();
    let original = original.to_vec();
    let caller = thread::current().id();
    let replacement = Arc::new(Mutex::new(Some(replacement)));
    let pending = replacement.clone();
    // What the JVM supplied instead of the captured bytes, for the error below.
    let seen = Arc::new(Mutex::new(None));
    let seen_by_hook = seen.clone();
    session
        .enable_class_file_load_hook(move |event| {
            if !event.redefining
                || caller != thread::current().id()
                || event.name.is_some_and(|value| value.to_bytes() != name)
            {
                return None;
            }
            if event.bytes != original {
                let at = event
                    .bytes
                    .iter()
                    .zip(&original)
                    .position(|(a, b)| a != b)
                    .unwrap_or(event.bytes.len().min(original.len()));
                *seen_by_hook.lock().unwrap() = Some(format!(
                    "{} bytes supplied, {} captured, first difference at {at}",
                    event.bytes.len(),
                    original.len()
                ));
                return None;
            }
            pending.lock().unwrap().take()
        })
        .map_err(map_jvm_error)?;
    let retransform_res = session
        .retransform_classes(&[class])
        .map_err(|e| during("hook install", e));
    let disable_res = session
        .disable_class_file_load_hook()
        .map_err(map_jvm_error);
    retransform_res?;
    disable_res?;
    if replacement.lock().unwrap().is_some() {
        let seen = seen.lock().unwrap().take();
        return Err(BridgeError::Jvm {
            message: format!(
                "JVMTI hook class changed during installation ({})",
                seen.as_deref()
                    .unwrap_or("no class file event on this thread")
            ),
        });
    }
    Ok(())
}
