use crate::{
    BridgeError, Result,
    environment::{load_class, map_local_jni_error},
};
use jvm_link::jni::{
    Env,
    ids::{JFieldID, JMethodID, JStaticFieldID, JStaticMethodID},
    objects::{JClass, JObject, JValue},
    refs::Global,
    signature::{JavaType, Primitive, ReturnType, RuntimeFieldSignature, RuntimeMethodSignature},
    strings::JNIString,
};
use mc_mappings::{ClassId, FieldId, MethodId, ResolveError, ResolvedMember, Selection};
use std::{collections::HashMap, sync::Mutex};

/// Semantic symbols with version-specific JVM descriptors.
pub(crate) const SYM_ENTITY_FALL_DISTANCE: &str = "minecraft.entity.fall_distance";
pub(crate) const SYM_GAME_RENDERER_GET_FOV: &str = "minecraft.game_renderer.get_fov";
pub(crate) const SYM_ITEM_COOLDOWNS_GET_PERCENT: &str =
    "minecraft.item_cooldowns.get_cooldown_percent";
pub(crate) const SYM_ITEM_STACK_GET_ITEM: &str = "minecraft.item_stack.get_item";
pub(crate) const SYM_MOVE_ENTITY_PACKET_GET_Y_ROT: &str = "minecraft.move_entity_packet.get_y_rot";
pub(crate) const SYM_MOVE_ENTITY_PACKET_GET_X_ROT: &str = "minecraft.move_entity_packet.get_x_rot";

const SYM_CAMERA: &str = "minecraft.camera";
const SYM_ITEM: &str = "minecraft.item";
const SYM_ITEM_STACK: &str = "minecraft.item_stack";

/// Expected shape of a Java field, verified before any JNI lookup or access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExpectedField {
    pub(crate) is_static: bool,
    pub(crate) ty: JavaType,
}

impl ExpectedField {
    #[allow(dead_code)] // Used by upcoming domain operations and technical host tests.
    pub(crate) const fn instance(ty: JavaType) -> Self {
        Self {
            is_static: false,
            ty,
        }
    }

    #[allow(dead_code)] // Used by upcoming domain operations and technical host tests.
    pub(crate) const fn static_field(ty: JavaType) -> Self {
        Self {
            is_static: true,
            ty,
        }
    }
}

/// Expected shape of a Java method (or constructor), verified before any JNI lookup or call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExpectedMethod<'a> {
    pub(crate) is_static: bool,
    pub(crate) args: &'a [JavaType],
    pub(crate) ret: ReturnType,
}

impl<'a> ExpectedMethod<'a> {
    #[allow(dead_code)] // Used by upcoming domain operations and technical host tests.
    pub(crate) const fn instance(args: &'a [JavaType], ret: ReturnType) -> Self {
        Self {
            is_static: false,
            args,
            ret,
        }
    }

    #[allow(dead_code)] // Used by upcoming domain operations and technical host tests.
    pub(crate) const fn static_method(args: &'a [JavaType], ret: ReturnType) -> Self {
        Self {
            is_static: true,
            args,
            ret,
        }
    }
}

/// Cached JNI field identifier (instance or static).
#[derive(Clone, Copy, Debug)]
pub(crate) enum FieldHandle {
    Instance(JFieldID),
    Static(JStaticFieldID),
}

/// Cached JNI method identifier (instance/constructor or static).
#[derive(Clone, Copy, Debug)]
pub(crate) enum MethodHandle {
    Instance(JMethodID),
    Static(JStaticMethodID),
}

/// Resolved, signature-checked field metadata returned from [`MemberCache`].
#[derive(Clone, Debug)]
pub(crate) struct ResolvedField {
    pub(crate) owner_runtime: String,
    pub(crate) handle: FieldHandle,
    pub(crate) ty: JavaType,
    pub(crate) descriptor: String,
}

impl ResolvedField {
    pub(crate) fn is_static(&self) -> bool {
        matches!(self.handle, FieldHandle::Static(_))
    }

    pub(crate) fn instance_id(&self, symbol: &str) -> Result<JFieldID> {
        match self.handle {
            FieldHandle::Instance(id) => Ok(id),
            FieldHandle::Static(_) => Err(signature_mismatch(
                symbol,
                "expected instance field, resolved static field",
            )),
        }
    }

    #[allow(dead_code)] // Used by upcoming domain operations and technical host tests.
    pub(crate) fn static_id(&self, symbol: &str) -> Result<JStaticFieldID> {
        match self.handle {
            FieldHandle::Static(id) => Ok(id),
            FieldHandle::Instance(_) => Err(signature_mismatch(
                symbol,
                "expected static field, resolved instance field",
            )),
        }
    }
}

/// Resolved, signature-checked method metadata returned from [`MemberCache`].
#[derive(Clone, Debug)]
pub(crate) struct ResolvedMethod {
    pub(crate) owner_runtime: String,
    pub(crate) handle: MethodHandle,
    pub(crate) args: Vec<JavaType>,
    pub(crate) ret: ReturnType,
    pub(crate) descriptor: String,
}

impl ResolvedMethod {
    pub(crate) fn is_static(&self) -> bool {
        matches!(self.handle, MethodHandle::Static(_))
    }

    pub(crate) fn instance_id(&self, symbol: &str) -> Result<JMethodID> {
        match self.handle {
            MethodHandle::Instance(id) => Ok(id),
            MethodHandle::Static(_) => Err(signature_mismatch(
                symbol,
                "expected instance method, resolved static method",
            )),
        }
    }

    #[allow(dead_code)] // Used by upcoming domain operations and technical host tests.
    pub(crate) fn static_id(&self, symbol: &str) -> Result<JStaticMethodID> {
        match self.handle {
            MethodHandle::Static(id) => Ok(id),
            MethodHandle::Instance(_) => Err(signature_mismatch(
                symbol,
                "expected static method, resolved instance method",
            )),
        }
    }
}

/// Descriptor-driven variant for `minecraft.entity.fall_distance`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FallDistanceType {
    Float,
    Double,
}

/// Descriptor-driven variant for `minecraft.game_renderer.get_fov`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FovReturnType {
    Double,
    Float,
}

/// Descriptor-driven variant for `minecraft.item_cooldowns.get_cooldown_percent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CooldownPercentArg {
    Item,
    ItemStack,
}

/// Descriptor-driven variant for `minecraft.move_entity_packet.get_y_rot` / `get_x_rot`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MoveEntityRotType {
    Byte,
    Float,
}

/// Converts a Minecraft 1.21 packed packet rotation byte into degrees (matches `Mth.unpackDegrees`).
pub(crate) fn unpack_packet_degrees(packed: i8) -> f32 {
    (i32::from(packed) * 360) as f32 / 256.0
}

pub(crate) fn classify_fall_distance(member: &ResolvedMember<'_>) -> Result<FallDistanceType> {
    classify_fall_distance_parts(member.is_static, &member.descriptor)
}

fn classify_fall_distance_parts(is_static: bool, descriptor: &str) -> Result<FallDistanceType> {
    if is_static {
        return Err(signature_mismatch(
            SYM_ENTITY_FALL_DISTANCE,
            "expected instance field, resolved static field",
        ));
    }
    match descriptor {
        "F" => Ok(FallDistanceType::Float),
        "D" => Ok(FallDistanceType::Double),
        _ => Err(signature_mismatch(
            SYM_ENTITY_FALL_DISTANCE,
            "expected float (F) or double (D) field descriptor",
        )),
    }
}

pub(crate) fn classify_get_fov(
    selection: Selection<'_>,
    member: &ResolvedMember<'_>,
) -> Result<FovReturnType> {
    classify_get_fov_parts(selection, member.is_static, &member.descriptor)
}

fn classify_get_fov_parts(
    selection: Selection<'_>,
    is_static: bool,
    descriptor: &str,
) -> Result<FovReturnType> {
    if is_static {
        return Err(signature_mismatch(
            SYM_GAME_RENDERER_GET_FOV,
            "expected instance method, resolved static method",
        ));
    }
    let camera_runtime = resolve_class_mapping(selection, SYM_CAMERA)?;
    let expected_double = format!("(L{camera_runtime};FZ)D");
    let expected_float = format!("(L{camera_runtime};FZ)F");
    if descriptor == expected_double {
        Ok(FovReturnType::Double)
    } else if descriptor == expected_float {
        Ok(FovReturnType::Float)
    } else {
        Err(signature_mismatch(
            SYM_GAME_RENDERER_GET_FOV,
            "expected (Camera, float, boolean) -> double|float method descriptor",
        ))
    }
}

pub(crate) fn classify_cooldown_percent(
    selection: Selection<'_>,
    member: &ResolvedMember<'_>,
) -> Result<CooldownPercentArg> {
    classify_cooldown_percent_parts(selection, member.is_static, &member.descriptor)
}

fn classify_cooldown_percent_parts(
    selection: Selection<'_>,
    is_static: bool,
    descriptor: &str,
) -> Result<CooldownPercentArg> {
    if is_static {
        return Err(signature_mismatch(
            SYM_ITEM_COOLDOWNS_GET_PERCENT,
            "expected instance method, resolved static method",
        ));
    }
    let item_runtime = resolve_class_mapping(selection, SYM_ITEM)?;
    let item_stack_runtime = resolve_class_mapping(selection, SYM_ITEM_STACK)?;
    let expected_item = format!("(L{item_runtime};F)F");
    let expected_item_stack = format!("(L{item_stack_runtime};F)F");
    if descriptor == expected_item {
        Ok(CooldownPercentArg::Item)
    } else if descriptor == expected_item_stack {
        Ok(CooldownPercentArg::ItemStack)
    } else {
        Err(signature_mismatch(
            SYM_ITEM_COOLDOWNS_GET_PERCENT,
            "expected (Item|ItemStack, float) -> float method descriptor",
        ))
    }
}

pub(crate) fn classify_move_entity_rot(
    symbol: &str,
    member: &ResolvedMember<'_>,
) -> Result<MoveEntityRotType> {
    classify_move_entity_rot_parts(symbol, member.is_static, &member.descriptor)
}

fn classify_move_entity_rot_parts(
    symbol: &str,
    is_static: bool,
    descriptor: &str,
) -> Result<MoveEntityRotType> {
    if is_static {
        return Err(signature_mismatch(
            symbol,
            "expected instance method, resolved static method",
        ));
    }
    match descriptor {
        "()B" => Ok(MoveEntityRotType::Byte),
        "()F" => Ok(MoveEntityRotType::Float),
        _ => Err(signature_mismatch(
            symbol,
            "expected () -> byte|float method descriptor",
        )),
    }
}

struct CacheState {
    destroyed: bool,
    generation: u64,
    class_loader: Option<Global<JObject<'static>>>,
    /// Strong global references keyed by JVM runtime internal class name.
    /// Pinning declaring classes keeps all cached `jfieldID`/`jmethodID` valid per JNI spec.
    classes: HashMap<String, Global<JClass<'static>>>,
    fields: HashMap<String, ResolvedField>,
    methods: HashMap<String, ResolvedMethod>,
}

/// Session- and classloader-scoped cache of Java `Class<?>` globals and JNI member IDs.
///
/// Never stored in process globals: every [`crate::Session`] owns its own [`MemberCache`]
/// and releases all `Global` references inside a `jvm-link` scope before `Connection::close`.
pub(crate) struct MemberCache {
    selection: Selection<'static>,
    state: Mutex<CacheState>,
}

impl MemberCache {
    pub(crate) fn new(
        selection: Selection<'static>,
        game_class_loader: Global<JObject<'static>>,
    ) -> Self {
        Self {
            selection,
            state: Mutex::new(CacheState {
                destroyed: false,
                generation: 0,
                class_loader: Some(game_class_loader),
                classes: HashMap::new(),
                fields: HashMap::new(),
                methods: HashMap::new(),
            }),
        }
    }

    pub(crate) fn selection(&self) -> Selection<'static> {
        self.selection
    }

    /// Returns whether `symbol` exists in the session's Minecraft version according to `mc-mappings`.
    #[allow(dead_code)] // Used by version-scoped operations and tests.
    pub(crate) fn is_symbol_in_version(&self, symbol: &str) -> bool {
        self.selection
            .dataset
            .catalog
            .exists_in(symbol, &self.selection.configuration.minecraft_version)
    }

    /// Returns `(cached_classes, cached_fields, cached_methods)` counts (for diagnostics/tests).
    #[allow(dead_code)] // Used by technical host tests.
    pub(crate) fn stats(&self) -> (usize, usize, usize) {
        let state = self.lock();
        (state.classes.len(), state.fields.len(), state.methods.len())
    }

    /// Returns whether the cache has already been destroyed and all globals released.
    pub(crate) fn is_destroyed(&self) -> bool {
        let state = self.lock();
        state.destroyed && state.class_loader.is_none() && state.classes.is_empty()
    }

    /// Returns a fresh local reference to the bound game `ClassLoader`.
    pub(crate) fn local_class_loader<'local>(
        &self,
        env: &mut Env<'local>,
    ) -> Result<JObject<'local>> {
        let state = self.lock();
        if state.destroyed {
            return Err(BridgeError::Disconnected);
        }
        let Some(loader) = state.class_loader.as_ref() else {
            return Err(BridgeError::Disconnected);
        };
        env.new_local_ref(loader)
            .map_err(|e| map_local_jni_error(env, e))
    }

    /// Invalidates all cached class globals and member IDs while keeping the session and
    /// classloader alive. Must be called inside an active `jvm-link` `Env` scope so `Global`
    /// references are deleted without attaching a thread via `jni`.
    #[allow(dead_code)] // Used by session invalidation and technical host tests.
    pub(crate) fn invalidate_in_env(&self, _env: &mut Env<'_>) -> Result<()> {
        let dropped_classes = {
            let mut state = self.lock();
            if state.destroyed {
                return Err(BridgeError::Disconnected);
            }
            state.generation = state.generation.wrapping_add(1);
            state.fields.clear();
            state.methods.clear();
            std::mem::take(&mut state.classes)
        };
        drop(dropped_classes);
        Ok(())
    }

    /// Verifies that the cache is still bound to `loader`. If `loader` is a different Java
    /// `ClassLoader` instance, invalidates all cached classes/members and rebinds to `loader`.
    /// Returns `Ok(true)` if the classloader changed and the cache was invalidated.
    #[allow(dead_code)] // Used by technical host tests and future classloader change checks.
    pub(crate) fn ensure_class_loader_in_env(
        &self,
        env: &mut Env<'_>,
        loader: &JObject<'_>,
    ) -> Result<bool> {
        if loader.is_null() {
            return Err(BridgeError::Jvm {
                message: "cannot bind member cache to null classloader".to_owned(),
            });
        }
        let current = self.local_class_loader(env)?;
        let same = env
            .is_same_object(&current, loader)
            .map_err(|e| map_local_jni_error(env, e));
        env.delete_local_ref(current);
        if same? {
            return Ok(false);
        }

        let new_global = env
            .new_global_ref(loader)
            .map_err(|e| map_local_jni_error(env, e))?;

        let (dropped_classes, dropped_loader) = {
            let mut state = self.lock();
            if state.destroyed {
                drop(state);
                drop(new_global);
                return Err(BridgeError::Disconnected);
            }
            state.generation = state.generation.wrapping_add(1);
            state.fields.clear();
            state.methods.clear();
            let old_classes = std::mem::take(&mut state.classes);
            let old_loader = state.class_loader.replace(new_global);
            (old_classes, old_loader)
        };
        drop(dropped_classes);
        drop(dropped_loader);
        Ok(true)
    }

    /// Permanently destroys the cache and releases all `Global` references (`JClass`es first,
    /// then the bound `ClassLoader`). Must be called inside an active `jvm-link` `Env` scope.
    pub(crate) fn destroy_in_env(&self, _env: &mut Env<'_>) {
        let (dropped_classes, dropped_loader) = {
            let mut state = self.lock();
            state.destroyed = true;
            state.generation = state.generation.wrapping_add(1);
            state.fields.clear();
            state.methods.clear();
            (
                std::mem::take(&mut state.classes),
                state.class_loader.take(),
            )
        };
        drop(dropped_classes);
        drop(dropped_loader);
    }

    /// Resolves and caches a Minecraft class by semantic identifier, returning a local `JClass`
    /// tied to the current JNI scope.
    #[allow(dead_code)] // Used by upcoming domain operations and technical host tests.
    pub(crate) fn class<'local>(
        &self,
        env: &mut Env<'local>,
        symbol: &str,
    ) -> Result<JClass<'local>> {
        let runtime_name = resolve_class_mapping(self.selection, symbol)?;
        self.class_by_runtime_name(env, runtime_name)
    }

    /// Like [`Self::class`], but returns `Ok(None)` when `symbol` is version-scoped to another
    /// Minecraft version (`ResolveError::AbsentInVersion`).
    #[allow(dead_code)] // Used by version-scoped operations and technical host tests.
    pub(crate) fn try_class<'local>(
        &self,
        env: &mut Env<'local>,
        symbol: &str,
    ) -> Result<Option<JClass<'local>>> {
        match resolve_class_mapping_opt(self.selection, symbol)? {
            Some(runtime_name) => self.class_by_runtime_name(env, runtime_name).map(Some),
            None => Ok(None),
        }
    }

    /// Returns a local `JClass` for the declaring class of a resolved field (for static access).
    #[allow(dead_code)] // Used by static field access and technical host tests.
    pub(crate) fn field_owner_class<'local>(
        &self,
        env: &mut Env<'local>,
        field: &ResolvedField,
    ) -> Result<JClass<'local>> {
        self.class_by_runtime_name(env, &field.owner_runtime)
    }

    /// Returns a local `JClass` for the declaring class of a resolved method (for static calls
    /// and `<init>` constructors).
    #[allow(dead_code)] // Used by static method/constructor calls and technical host tests.
    pub(crate) fn method_owner_class<'local>(
        &self,
        env: &mut Env<'local>,
        method: &ResolvedMethod,
    ) -> Result<JClass<'local>> {
        self.class_by_runtime_name(env, &method.owner_runtime)
    }

    /// Returns a local `JClass` for a runtime internal class name, caching its `Global<JClass>`.
    pub(crate) fn class_by_runtime_name<'local>(
        &self,
        env: &mut Env<'local>,
        runtime_name: &str,
    ) -> Result<JClass<'local>> {
        loop {
            let (observed_gen, local_loader) = {
                let state = self.lock();
                if state.destroyed {
                    return Err(BridgeError::Disconnected);
                }
                if let Some(global) = state.classes.get(runtime_name) {
                    return env
                        .new_local_ref(global)
                        .map_err(|e| map_local_jni_error(env, e));
                }
                let Some(loader) = state.class_loader.as_ref() else {
                    return Err(BridgeError::Disconnected);
                };
                let local_loader = env
                    .new_local_ref(loader)
                    .map_err(|e| map_local_jni_error(env, e))?;
                (state.generation, local_loader)
            };

            let loaded = load_class(env, &local_loader, runtime_name);
            env.delete_local_ref(local_loader);
            let cls = loaded.map_err(|e| map_jvm_link_local_error(env, e))?;

            let global = match env.new_global_ref(&cls) {
                Ok(g) => g,
                Err(e) => {
                    env.delete_local_ref(cls);
                    return Err(map_local_jni_error(env, e));
                }
            };

            enum InsertOutcome<'local> {
                Inserted(JClass<'local>),
                Existing {
                    local: Result<JClass<'local>>,
                    unused_local: JClass<'local>,
                    unused_global: Global<JClass<'static>>,
                },
                Destroyed {
                    unused_local: JClass<'local>,
                    unused_global: Global<JClass<'static>>,
                },
                Retry {
                    unused_local: JClass<'local>,
                    unused_global: Global<JClass<'static>>,
                },
            }

            let outcome = {
                let mut state = self.lock();
                if state.destroyed {
                    InsertOutcome::Destroyed {
                        unused_local: cls,
                        unused_global: global,
                    }
                } else if state.generation != observed_gen {
                    InsertOutcome::Retry {
                        unused_local: cls,
                        unused_global: global,
                    }
                } else if let Some(existing) = state.classes.get(runtime_name) {
                    let local = env
                        .new_local_ref(existing)
                        .map_err(|e| map_local_jni_error(env, e));
                    InsertOutcome::Existing {
                        local,
                        unused_local: cls,
                        unused_global: global,
                    }
                } else {
                    state.classes.insert(runtime_name.to_owned(), global);
                    InsertOutcome::Inserted(cls)
                }
            };

            match outcome {
                InsertOutcome::Inserted(local_cls) => return Ok(local_cls),
                InsertOutcome::Existing {
                    local,
                    unused_local,
                    unused_global,
                } => {
                    // A racing thread inserted first; drop our extra local + global ref inside Env.
                    env.delete_local_ref(unused_local);
                    drop(unused_global);
                    return local;
                }
                InsertOutcome::Destroyed {
                    unused_local,
                    unused_global,
                } => {
                    env.delete_local_ref(unused_local);
                    drop(unused_global);
                    return Err(BridgeError::Disconnected);
                }
                InsertOutcome::Retry {
                    unused_local,
                    unused_global,
                } => {
                    // Cache was invalidated or rebound concurrently; discard and retry.
                    env.delete_local_ref(unused_local);
                    drop(unused_global);
                }
            }
        }
    }

    /// Resolves, signature-checks, and caches a Java field by semantic identifier.
    /// Fails explicitly before any JNI call if `mc-mappings` does not match `expected`.
    #[allow(dead_code)] // Used by upcoming domain operations and technical host tests.
    pub(crate) fn field(
        &self,
        env: &mut Env<'_>,
        symbol: &str,
        expected: ExpectedField,
    ) -> Result<ResolvedField> {
        self.resolve_field_inner(env, symbol, Some(expected))
    }

    /// Like [`Self::field`], returning `Ok(None)` when `symbol` is absent in this version.
    #[allow(dead_code)] // Used by version-scoped operations and technical host tests.
    pub(crate) fn try_field(
        &self,
        env: &mut Env<'_>,
        symbol: &str,
        expected: ExpectedField,
    ) -> Result<Option<ResolvedField>> {
        match resolve_field_mapping_opt(self.selection, symbol)? {
            Some(member) => self
                .resolve_field_from_mapping(env, symbol, member, Some(expected))
                .map(Some),
            None => Ok(None),
        }
    }

    /// Resolves, signature-checks, and caches a Java method (or `<init>` constructor) by
    /// semantic identifier. Fails explicitly before any JNI call if `mc-mappings` does not
    /// match `expected`.
    #[allow(dead_code)] // Used by upcoming domain operations and technical host tests.
    pub(crate) fn method(
        &self,
        env: &mut Env<'_>,
        symbol: &str,
        expected: ExpectedMethod<'_>,
    ) -> Result<ResolvedMethod> {
        self.resolve_method_inner(env, symbol, Some(expected))
    }

    /// Like [`Self::method`], returning `Ok(None)` when `symbol` is absent in this version.
    #[allow(dead_code)] // Used by version-scoped operations and technical host tests.
    pub(crate) fn try_method(
        &self,
        env: &mut Env<'_>,
        symbol: &str,
        expected: ExpectedMethod<'_>,
    ) -> Result<Option<ResolvedMethod>> {
        match resolve_method_mapping_opt(self.selection, symbol)? {
            Some(member) => self
                .resolve_method_from_mapping(env, symbol, member, Some(expected))
                .map(Some),
            None => Ok(None),
        }
    }

    fn resolve_field_inner(
        &self,
        env: &mut Env<'_>,
        symbol: &str,
        expected: Option<ExpectedField>,
    ) -> Result<ResolvedField> {
        if let Some(cached) = self.cached_field(symbol)? {
            if let Some(exp) = expected {
                validate_field_expectation(symbol, cached.is_static(), cached.ty, exp)?;
            }
            return Ok(cached);
        }
        let member = resolve_field_mapping(self.selection, symbol)?;
        self.resolve_field_from_mapping(env, symbol, member, expected)
    }

    fn resolve_field_from_mapping(
        &self,
        env: &mut Env<'_>,
        symbol: &str,
        member: ResolvedMember<'static>,
        expected: Option<ExpectedField>,
    ) -> Result<ResolvedField> {
        let parsed = RuntimeFieldSignature::from_str(&member.descriptor).map_err(|e| {
            BridgeError::Mapping {
                symbol: symbol.to_owned(),
                source: ResolveError::InvalidData(format!("invalid JVM field descriptor: {e}")),
            }
        })?;
        let ty = parsed.field_signature().ty();
        if let Some(exp) = expected {
            validate_field_expectation(symbol, member.is_static, ty, exp)?;
        }

        loop {
            let observed_gen = {
                let state = self.lock();
                if state.destroyed {
                    return Err(BridgeError::Disconnected);
                }
                if let Some(existing) = state.fields.get(symbol) {
                    return Ok(existing.clone());
                }
                state.generation
            };

            let owner_cls = self.class_by_runtime_name(env, member.owner)?;
            let name = JNIString::new(member.runtime_name);
            let handle_res = if member.is_static {
                env.get_static_field_id(&owner_cls, &name, parsed.field_signature())
                    .map(FieldHandle::Static)
            } else {
                env.get_field_id(&owner_cls, &name, parsed.field_signature())
                    .map(FieldHandle::Instance)
            };
            env.delete_local_ref(owner_cls);
            let handle = handle_res.map_err(|e| map_member_lookup_error(env, symbol, e))?;

            let entry = ResolvedField {
                owner_runtime: member.owner.to_owned(),
                handle,
                ty,
                descriptor: member.descriptor.clone(),
            };

            let mut state = self.lock();
            if state.destroyed {
                return Err(BridgeError::Disconnected);
            }
            if state.generation != observed_gen {
                continue;
            }
            return Ok(state
                .fields
                .entry(symbol.to_owned())
                .or_insert(entry)
                .clone());
        }
    }

    fn resolve_method_inner(
        &self,
        env: &mut Env<'_>,
        symbol: &str,
        expected: Option<ExpectedMethod<'_>>,
    ) -> Result<ResolvedMethod> {
        if let Some(cached) = self.cached_method(symbol)? {
            if let Some(exp) = expected {
                validate_method_expectation(
                    symbol,
                    cached.is_static(),
                    &cached.args,
                    cached.ret,
                    exp,
                )?;
            }
            return Ok(cached);
        }
        let member = resolve_method_mapping(self.selection, symbol)?;
        self.resolve_method_from_mapping(env, symbol, member, expected)
    }

    fn resolve_method_from_mapping(
        &self,
        env: &mut Env<'_>,
        symbol: &str,
        member: ResolvedMember<'static>,
        expected: Option<ExpectedMethod<'_>>,
    ) -> Result<ResolvedMethod> {
        let parsed = RuntimeMethodSignature::from_str(&member.descriptor).map_err(|e| {
            BridgeError::Mapping {
                symbol: symbol.to_owned(),
                source: ResolveError::InvalidData(format!("invalid JVM method descriptor: {e}")),
            }
        })?;
        let sig = parsed.method_signature();
        if let Some(exp) = expected {
            validate_method_expectation(symbol, member.is_static, sig.args(), sig.ret(), exp)?;
        }

        loop {
            let observed_gen = {
                let state = self.lock();
                if state.destroyed {
                    return Err(BridgeError::Disconnected);
                }
                if let Some(existing) = state.methods.get(symbol) {
                    return Ok(existing.clone());
                }
                state.generation
            };

            let owner_cls = self.class_by_runtime_name(env, member.owner)?;
            let name = JNIString::new(member.runtime_name);
            let handle_res = if member.is_static {
                env.get_static_method_id(&owner_cls, &name, parsed.method_signature())
                    .map(MethodHandle::Static)
            } else {
                env.get_method_id(&owner_cls, &name, parsed.method_signature())
                    .map(MethodHandle::Instance)
            };
            env.delete_local_ref(owner_cls);
            let handle = handle_res.map_err(|e| map_member_lookup_error(env, symbol, e))?;

            let entry = ResolvedMethod {
                owner_runtime: member.owner.to_owned(),
                handle,
                args: sig.args().to_vec(),
                ret: sig.ret(),
                descriptor: member.descriptor.clone(),
            };

            let mut state = self.lock();
            if state.destroyed {
                return Err(BridgeError::Disconnected);
            }
            if state.generation != observed_gen {
                continue;
            }
            return Ok(state
                .methods
                .entry(symbol.to_owned())
                .or_insert(entry)
                .clone());
        }
    }

    /// Reads `minecraft.entity.fall_distance` (`float` in 1.21, `double` in 1.21.11) as `f64`.
    #[allow(dead_code)] // Used by player snapshot operations and technical host tests.
    pub(crate) fn read_entity_fall_distance(
        &self,
        env: &mut Env<'_>,
        entity: &JObject<'_>,
    ) -> Result<f64> {
        let (resolved, kind) = if let Some(cached) = self.cached_field(SYM_ENTITY_FALL_DISTANCE)? {
            let kind = classify_fall_distance_parts(cached.is_static(), &cached.descriptor)?;
            (cached, kind)
        } else {
            let member = resolve_field_mapping(self.selection, SYM_ENTITY_FALL_DISTANCE)?;
            let kind = classify_fall_distance(&member)?;
            let expected_ty = match kind {
                FallDistanceType::Float => JavaType::Primitive(Primitive::Float),
                FallDistanceType::Double => JavaType::Primitive(Primitive::Double),
            };
            let resolved = self.resolve_field_from_mapping(
                env,
                SYM_ENTITY_FALL_DISTANCE,
                member,
                Some(ExpectedField::instance(expected_ty)),
            )?;
            (resolved, kind)
        };
        let id = resolved.instance_id(SYM_ENTITY_FALL_DISTANCE)?;
        let val = unsafe { env.get_field_unchecked(entity, id, resolved.ty) }
            .map_err(|e| map_local_jni_error(env, e))?;
        match kind {
            FallDistanceType::Float => val
                .f()
                .map(f64::from)
                .map_err(|e| map_local_jni_error(env, e)),
            FallDistanceType::Double => val.d().map_err(|e| map_local_jni_error(env, e)),
        }
    }

    /// Calls `minecraft.game_renderer.get_fov` (returns `double` in 1.21, `float` in 1.21.11) as `f32`.
    #[allow(dead_code)] // Used by camera operations and technical host tests.
    pub(crate) fn call_game_renderer_get_fov(
        &self,
        env: &mut Env<'_>,
        game_renderer: &JObject<'_>,
        camera: &JObject<'_>,
        partial_tick: f32,
        use_fov_setting: bool,
    ) -> Result<f32> {
        let (resolved, kind) =
            if let Some(cached) = self.cached_method(SYM_GAME_RENDERER_GET_FOV)? {
                let kind =
                    classify_get_fov_parts(self.selection, cached.is_static(), &cached.descriptor)?;
                (cached, kind)
            } else {
                let member = resolve_method_mapping(self.selection, SYM_GAME_RENDERER_GET_FOV)?;
                let kind = classify_get_fov(self.selection, &member)?;
                let ret_ty = match kind {
                    FovReturnType::Double => ReturnType::Primitive(Primitive::Double),
                    FovReturnType::Float => ReturnType::Primitive(Primitive::Float),
                };
                const ARGS: [JavaType; 3] = [
                    JavaType::Object,
                    JavaType::Primitive(Primitive::Float),
                    JavaType::Primitive(Primitive::Boolean),
                ];
                let resolved = self.resolve_method_from_mapping(
                    env,
                    SYM_GAME_RENDERER_GET_FOV,
                    member,
                    Some(ExpectedMethod::instance(&ARGS, ret_ty)),
                )?;
                (resolved, kind)
            };
        let id = resolved.instance_id(SYM_GAME_RENDERER_GET_FOV)?;
        let raw_args = [
            JValue::Object(camera).as_jni(),
            JValue::Float(partial_tick).as_jni(),
            JValue::Bool(use_fov_setting).as_jni(),
        ];
        let val = unsafe { env.call_method_unchecked(game_renderer, id, resolved.ret, &raw_args) }
            .map_err(|e| map_local_jni_error(env, e))?;
        match kind {
            FovReturnType::Double => val
                .d()
                .map(|d| d as f32)
                .map_err(|e| map_local_jni_error(env, e)),
            FovReturnType::Float => val.f().map_err(|e| map_local_jni_error(env, e)),
        }
    }

    /// Calls `minecraft.item_cooldowns.get_cooldown_percent` (`(Item, float)` in 1.21,
    /// `(ItemStack, float)` in 1.21.11) starting from an `ItemStack` object.
    #[allow(dead_code)] // Used by cooldown operations and technical host tests.
    pub(crate) fn call_item_cooldown_percent(
        &self,
        env: &mut Env<'_>,
        cooldowns: &JObject<'_>,
        item_stack: &JObject<'_>,
        partial_tick: f32,
    ) -> Result<f32> {
        let ret_ty = ReturnType::Primitive(Primitive::Float);
        let (resolved, arg_kind) = if let Some(cached) =
            self.cached_method(SYM_ITEM_COOLDOWNS_GET_PERCENT)?
        {
            let kind = classify_cooldown_percent_parts(
                self.selection,
                cached.is_static(),
                &cached.descriptor,
            )?;
            (cached, kind)
        } else {
            let member = resolve_method_mapping(self.selection, SYM_ITEM_COOLDOWNS_GET_PERCENT)?;
            let kind = classify_cooldown_percent(self.selection, &member)?;
            const ARGS: [JavaType; 2] = [JavaType::Object, JavaType::Primitive(Primitive::Float)];
            let resolved = self.resolve_method_from_mapping(
                env,
                SYM_ITEM_COOLDOWNS_GET_PERCENT,
                member,
                Some(ExpectedMethod::instance(&ARGS, ret_ty)),
            )?;
            (resolved, kind)
        };
        let cooldown_id = resolved.instance_id(SYM_ITEM_COOLDOWNS_GET_PERCENT)?;

        match arg_kind {
            CooldownPercentArg::ItemStack => {
                let raw_args = [
                    JValue::Object(item_stack).as_jni(),
                    JValue::Float(partial_tick).as_jni(),
                ];
                let val =
                    unsafe { env.call_method_unchecked(cooldowns, cooldown_id, ret_ty, &raw_args) }
                        .map_err(|e| map_local_jni_error(env, e))?;
                val.f().map_err(|e| map_local_jni_error(env, e))
            }
            CooldownPercentArg::Item => {
                let get_item = self.resolve_method_inner(
                    env,
                    SYM_ITEM_STACK_GET_ITEM,
                    Some(ExpectedMethod::instance(&[], ReturnType::Object)),
                )?;
                let get_item_id = get_item.instance_id(SYM_ITEM_STACK_GET_ITEM)?;
                let item = unsafe {
                    env.call_method_unchecked(item_stack, get_item_id, ReturnType::Object, &[])
                }
                .and_then(|v| v.l())
                .map_err(|e| map_local_jni_error(env, e))?;

                let raw_args = [
                    JValue::Object(&item).as_jni(),
                    JValue::Float(partial_tick).as_jni(),
                ];
                let call_res =
                    unsafe { env.call_method_unchecked(cooldowns, cooldown_id, ret_ty, &raw_args) };
                env.delete_local_ref(item);
                let val = call_res.map_err(|e| map_local_jni_error(env, e))?;
                val.f().map_err(|e| map_local_jni_error(env, e))
            }
        }
    }

    /// Calls `minecraft.move_entity_packet.get_y_rot` (`byte` in 1.21, `float` in 1.21.11) as degrees `f32`.
    #[allow(dead_code)] // Used by packet hooks and technical host tests.
    pub(crate) fn call_move_entity_packet_y_rot(
        &self,
        env: &mut Env<'_>,
        packet: &JObject<'_>,
    ) -> Result<f32> {
        self.call_move_entity_packet_rot(env, packet, SYM_MOVE_ENTITY_PACKET_GET_Y_ROT)
    }

    /// Calls `minecraft.move_entity_packet.get_x_rot` (`byte` in 1.21, `float` in 1.21.11) as degrees `f32`.
    #[allow(dead_code)] // Used by packet hooks and technical host tests.
    pub(crate) fn call_move_entity_packet_x_rot(
        &self,
        env: &mut Env<'_>,
        packet: &JObject<'_>,
    ) -> Result<f32> {
        self.call_move_entity_packet_rot(env, packet, SYM_MOVE_ENTITY_PACKET_GET_X_ROT)
    }

    fn call_move_entity_packet_rot(
        &self,
        env: &mut Env<'_>,
        packet: &JObject<'_>,
        symbol: &str,
    ) -> Result<f32> {
        let (resolved, kind) = if let Some(cached) = self.cached_method(symbol)? {
            let kind =
                classify_move_entity_rot_parts(symbol, cached.is_static(), &cached.descriptor)?;
            (cached, kind)
        } else {
            let member = resolve_method_mapping(self.selection, symbol)?;
            let kind = classify_move_entity_rot(symbol, &member)?;
            let ret_ty = match kind {
                MoveEntityRotType::Byte => ReturnType::Primitive(Primitive::Byte),
                MoveEntityRotType::Float => ReturnType::Primitive(Primitive::Float),
            };
            let resolved = self.resolve_method_from_mapping(
                env,
                symbol,
                member,
                Some(ExpectedMethod::instance(&[], ret_ty)),
            )?;
            (resolved, kind)
        };
        let id = resolved.instance_id(symbol)?;
        let val = unsafe { env.call_method_unchecked(packet, id, resolved.ret, &[]) }
            .map_err(|e| map_local_jni_error(env, e))?;
        match kind {
            MoveEntityRotType::Byte => val
                .b()
                .map(unpack_packet_degrees)
                .map_err(|e| map_local_jni_error(env, e)),
            MoveEntityRotType::Float => val.f().map_err(|e| map_local_jni_error(env, e)),
        }
    }

    fn cached_field(&self, symbol: &str) -> Result<Option<ResolvedField>> {
        let state = self.lock();
        if state.destroyed {
            return Err(BridgeError::Disconnected);
        }
        Ok(state.fields.get(symbol).cloned())
    }

    fn cached_method(&self, symbol: &str) -> Result<Option<ResolvedMethod>> {
        let state = self.lock();
        if state.destroyed {
            return Err(BridgeError::Disconnected);
        }
        Ok(state.methods.get(symbol).cloned())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn resolve_class_mapping<'a>(selection: Selection<'a>, symbol: &str) -> Result<&'a str> {
    let id = parse_class_id(symbol)?;
    selection
        .class(&id)
        .map(|c| c.runtime_name)
        .map_err(|source| BridgeError::Mapping {
            symbol: symbol.to_owned(),
            source,
        })
}

fn resolve_class_mapping_opt<'a>(
    selection: Selection<'a>,
    symbol: &str,
) -> Result<Option<&'a str>> {
    let id = parse_class_id(symbol)?;
    match selection.class(&id) {
        Ok(c) => Ok(Some(c.runtime_name)),
        Err(ResolveError::AbsentInVersion { .. }) => Ok(None),
        Err(source) => Err(BridgeError::Mapping {
            symbol: symbol.to_owned(),
            source,
        }),
    }
}

fn resolve_field_mapping<'a>(selection: Selection<'a>, symbol: &str) -> Result<ResolvedMember<'a>> {
    let id = parse_field_id(symbol)?;
    selection.field(&id).map_err(|source| BridgeError::Mapping {
        symbol: symbol.to_owned(),
        source,
    })
}

fn resolve_field_mapping_opt<'a>(
    selection: Selection<'a>,
    symbol: &str,
) -> Result<Option<ResolvedMember<'a>>> {
    let id = parse_field_id(symbol)?;
    match selection.field(&id) {
        Ok(m) => Ok(Some(m)),
        Err(ResolveError::AbsentInVersion { .. }) => Ok(None),
        Err(source) => Err(BridgeError::Mapping {
            symbol: symbol.to_owned(),
            source,
        }),
    }
}

fn resolve_method_mapping<'a>(
    selection: Selection<'a>,
    symbol: &str,
) -> Result<ResolvedMember<'a>> {
    let id = parse_method_id(symbol)?;
    selection
        .method(&id)
        .map_err(|source| BridgeError::Mapping {
            symbol: symbol.to_owned(),
            source,
        })
}

fn resolve_method_mapping_opt<'a>(
    selection: Selection<'a>,
    symbol: &str,
) -> Result<Option<ResolvedMember<'a>>> {
    let id = parse_method_id(symbol)?;
    match selection.method(&id) {
        Ok(m) => Ok(Some(m)),
        Err(ResolveError::AbsentInVersion { .. }) => Ok(None),
        Err(source) => Err(BridgeError::Mapping {
            symbol: symbol.to_owned(),
            source,
        }),
    }
}

fn parse_class_id(symbol: &str) -> Result<ClassId> {
    symbol.parse().map_err(|e| BridgeError::Mapping {
        symbol: symbol.to_owned(),
        source: ResolveError::InvalidData(format!("invalid class identifier: {e}")),
    })
}

fn parse_field_id(symbol: &str) -> Result<FieldId> {
    symbol.parse().map_err(|e| BridgeError::Mapping {
        symbol: symbol.to_owned(),
        source: ResolveError::InvalidData(format!("invalid field identifier: {e}")),
    })
}

fn parse_method_id(symbol: &str) -> Result<MethodId> {
    symbol.parse().map_err(|e| BridgeError::Mapping {
        symbol: symbol.to_owned(),
        source: ResolveError::InvalidData(format!("invalid method identifier: {e}")),
    })
}

fn validate_field_expectation(
    symbol: &str,
    actual_static: bool,
    actual_ty: JavaType,
    expected: ExpectedField,
) -> Result<()> {
    if actual_static != expected.is_static {
        return Err(signature_mismatch(
            symbol,
            format!(
                "static flag mismatch: expected static={}, resolved static={actual_static}",
                expected.is_static
            ),
        ));
    }
    if actual_ty != expected.ty {
        return Err(signature_mismatch(
            symbol,
            format!(
                "field type mismatch: expected {}, resolved {actual_ty}",
                expected.ty
            ),
        ));
    }
    Ok(())
}

fn validate_method_expectation(
    symbol: &str,
    actual_static: bool,
    actual_args: &[JavaType],
    actual_ret: ReturnType,
    expected: ExpectedMethod<'_>,
) -> Result<()> {
    if actual_static != expected.is_static {
        return Err(signature_mismatch(
            symbol,
            format!(
                "static flag mismatch: expected static={}, resolved static={actual_static}",
                expected.is_static
            ),
        ));
    }
    if actual_args != expected.args || actual_ret != expected.ret {
        return Err(signature_mismatch(
            symbol,
            format!(
                "method signature mismatch: expected ({})->{}, resolved ({})->{actual_ret}",
                format_java_types(expected.args),
                expected.ret,
                format_java_types(actual_args),
            ),
        ));
    }
    Ok(())
}

fn format_java_types(types: &[JavaType]) -> String {
    types.iter().map(ToString::to_string).collect()
}

fn signature_mismatch(symbol: &str, detail: impl Into<String>) -> BridgeError {
    BridgeError::Mapping {
        symbol: symbol.to_owned(),
        source: ResolveError::InvalidData(detail.into()),
    }
}

fn map_member_lookup_error(
    env: &mut Env<'_>,
    symbol: &str,
    error: jvm_link::jni::errors::Error,
) -> BridgeError {
    use crate::session::describe_throwable;
    use jvm_link::jni::errors::Error as JniError;

    // `jni` 0.22's `get_*_id` catches NoSuchFieldError/NoSuchMethodError/ExceptionInInitializerError
    // internally before returning; convert them back into BridgeError::Java without leaking
    // obfuscated runtime member names.
    match error {
        JniError::FieldNotFound { .. } => BridgeError::Java {
            class: "java.lang.NoSuchFieldError".to_owned(),
            message: Some(format!("field not found for {symbol}")),
        },
        JniError::MethodNotFound { .. } => BridgeError::Java {
            class: "java.lang.NoSuchMethodError".to_owned(),
            message: Some(format!("method not found for {symbol}")),
        },
        JniError::ExceptionInInitializer { exception } => {
            let message = exception.and_then(|global| {
                let msg = match env.new_local_ref(&global) {
                    Ok(local) => {
                        let (cause_cls, cause_msg) = describe_throwable(env, &local);
                        env.delete_local_ref(local);
                        Some(match cause_msg {
                            Some(m) => format!("{symbol}: {cause_cls}: {m}"),
                            None => format!("{symbol}: {cause_cls}"),
                        })
                    }
                    Err(_) => {
                        env.exception_clear();
                        None
                    }
                };
                drop(global);
                msg
            });
            BridgeError::Java {
                class: "java.lang.ExceptionInInitializerError".to_owned(),
                message,
            }
        }
        other => map_local_jni_error(env, other),
    }
}

fn map_jvm_link_local_error(env: &mut Env<'_>, error: jvm_link::Error) -> BridgeError {
    match error {
        jvm_link::Error::Operation(jni_err) => map_local_jni_error(env, jni_err),
        jvm_link::Error::Closing | jvm_link::Error::Closed => BridgeError::Disconnected,
        other => BridgeError::Jvm {
            message: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::dataset;
    use mc_mappings::{Launcher, Loader};
    use std::collections::HashSet;

    const MATRIX: &[(&str, Launcher, Loader)] = &[
        ("1.21", Launcher::Standard, Loader::None),
        ("1.21", Launcher::Standard, Loader::Fabric),
        ("1.21", Launcher::Standard, Loader::Forge),
        ("1.21", Launcher::Lunar, Loader::None),
        ("1.21", Launcher::Lunar, Loader::Fabric),
        ("1.21.11", Launcher::Standard, Loader::None),
        ("1.21.11", Launcher::Standard, Loader::Fabric),
        ("1.21.11", Launcher::Standard, Loader::Forge),
        ("1.21.11", Launcher::Lunar, Loader::None),
        ("1.21.11", Launcher::Lunar, Loader::Fabric),
    ];

    const SYMBOLS_MD: &str = include_str!("../spec/integration/symbols.md");

    /// Extracts every `minecraft.<id>` token referenced in `spec/integration/symbols.md`.
    fn extract_spec_class_ids(markdown: &str) -> Vec<String> {
        let mut out = Vec::new();
        for line in markdown.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("| `minecraft.")
                && let Some((name, _)) = rest.split_once('`')
            {
                out.push(format!("minecraft.{name}"));
            }
        }
        out
    }

    #[test]
    fn audit_all_spec_symbols_resolve_across_all_ten_matrix_configurations() {
        let ds = dataset().expect("dataset loads");
        assert!(
            ds.data_version.get() >= 2,
            "expected mc-mappings data_version >= 2, got {}",
            ds.data_version.get()
        );

        let report = ds.audit();
        assert!(
            report.is_ok(),
            "mc-mappings audit reported problems: {:?}",
            report.problems
        );
        assert_eq!(report.configurations.len(), MATRIX.len());

        // Cross-check every common class listed in spec/integration/symbols.md plus the 2
        // 1.21.11-only scoped classes against mc-mappings' catalog.
        let spec_common_classes = extract_spec_class_ids(SYMBOLS_MD);
        assert_eq!(
            spec_common_classes.len(),
            77,
            "spec/integration/symbols.md must list 77 common classes"
        );
        let catalog_classes: HashSet<&str> =
            ds.catalog.classes.iter().map(|c| c.as_str()).collect();
        for cls in &spec_common_classes {
            assert!(
                catalog_classes.contains(cls.as_str()),
                "spec class {cls} missing from mc-mappings catalog"
            );
        }
        let expected_scoped_classes = [
            "minecraft.position_move_rotation",
            "minecraft.entity_position_sync_packet",
        ];
        for cls in expected_scoped_classes {
            assert!(
                SYMBOLS_MD.contains(&cls["minecraft.".len()..]),
                "spec/integration/symbols.md missing scoped class {cls}"
            );
            assert!(catalog_classes.contains(cls));
        }
        assert_eq!(
            ds.catalog.classes.len(),
            spec_common_classes.len() + expected_scoped_classes.len()
        );

        // Verify every scoped symbol in mc-mappings matches spec/integration/symbols.md
        // (8 in 1.21 only, 12 in 1.21.11 only = 20 total).
        let expected_121_only: HashSet<&str> = [
            "minecraft.set_entity_motion_packet.get_xa",
            "minecraft.set_entity_motion_packet.get_ya",
            "minecraft.set_entity_motion_packet.get_za",
            "minecraft.teleport_entity_packet.get_x",
            "minecraft.teleport_entity_packet.get_y",
            "minecraft.teleport_entity_packet.get_z",
            "minecraft.teleport_entity_packet.get_y_rot",
            "minecraft.teleport_entity_packet.get_x_rot",
        ]
        .into_iter()
        .collect();
        let expected_12111_only: HashSet<&str> = [
            "minecraft.position_move_rotation",
            "minecraft.entity_position_sync_packet",
            "minecraft.set_entity_motion_packet.get_movement",
            "minecraft.teleport_entity_packet.change",
            "minecraft.teleport_entity_packet.relatives",
            "minecraft.position_move_rotation.position",
            "minecraft.position_move_rotation.y_rot",
            "minecraft.position_move_rotation.x_rot",
            "minecraft.entity_position_sync_packet.id",
            "minecraft.entity_position_sync_packet.values",
            "minecraft.entity_position_sync_packet.on_ground",
            "minecraft.client_packet_listener.handle_entity_position_sync",
        ]
        .into_iter()
        .collect();
        let mut actual_121_only = HashSet::new();
        let mut actual_12111_only = HashSet::new();
        for scope in &ds.catalog.scoped {
            match scope.minecraft_versions.as_slice() {
                [v] if v == "1.21" => {
                    assert!(actual_121_only.insert(scope.id.as_str()));
                }
                [v] if v == "1.21.11" => {
                    assert!(actual_12111_only.insert(scope.id.as_str()));
                }
                other => panic!("unexpected version scope for {}: {other:?}", scope.id),
            }
        }
        assert_eq!(actual_121_only, expected_121_only);
        assert_eq!(actual_12111_only, expected_12111_only);

        // Verify the total member count in spec/integration/symbols.md's common table matches
        // the common (non-scoped, non-version-specific-type) field + method count.
        let mut spec_common_members = 0usize;
        for line in SYMBOLS_MD.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("| `minecraft.") {
                let cols: Vec<&str> = trimmed.split('|').collect();
                let members_col = cols[3].trim();
                if members_col != "—" {
                    spec_common_members += members_col.split(',').count();
                }
            }
        }
        // 89 fields - 1 versioned (fall_distance) + 167 common methods - 4 versioned = 251
        assert_eq!(spec_common_members, 251);

        // Verify Lunar + Forge and unsupported versions remain rejected.
        for v in ["1.21", "1.21.11"] {
            assert!(matches!(
                ds.select(v, Launcher::Lunar, Loader::Forge),
                Err(ResolveError::UnsupportedConfiguration { .. })
            ));
        }

        // Verify exact counts and JNI descriptor parseability on all 10 matrix configurations.
        for &(version, launcher, loader) in MATRIX {
            let selection = ds
                .select(version, launcher, loader)
                .unwrap_or_else(|e| panic!("select {version} {launcher:?} {loader:?}: {e}"));

            let (mut classes, mut fields, mut methods) = (0usize, 0usize, 0usize);
            let mut absent_scoped = 0usize;

            for id in &ds.catalog.classes {
                if ds.catalog.exists_in(id.as_str(), version) {
                    let resolved = selection.class(id).unwrap_or_else(|e| {
                        panic!("class {id} failed on {version} {launcher:?} {loader:?}: {e}")
                    });
                    assert!(!resolved.runtime_name.is_empty());
                    classes += 1;
                } else {
                    assert!(matches!(
                        selection.class(id),
                        Err(ResolveError::AbsentInVersion { .. })
                    ));
                    assert_eq!(resolve_class_mapping_opt(selection, id.as_str()), Ok(None));
                    absent_scoped += 1;
                }
            }

            for id in &ds.catalog.fields {
                if ds.catalog.exists_in(id.as_str(), version) {
                    let resolved = selection.field(id).unwrap_or_else(|e| {
                        panic!("field {id} failed on {version} {launcher:?} {loader:?}: {e}")
                    });
                    RuntimeFieldSignature::from_str(&resolved.descriptor).unwrap_or_else(|e| {
                        panic!(
                            "invalid JNI field descriptor for {id} on {version} {launcher:?} {loader:?}: {e}"
                        )
                    });
                    fields += 1;
                } else {
                    assert!(matches!(
                        selection.field(id),
                        Err(ResolveError::AbsentInVersion { .. })
                    ));
                    assert_eq!(resolve_field_mapping_opt(selection, id.as_str()), Ok(None));
                    absent_scoped += 1;
                }
            }

            for id in &ds.catalog.methods {
                if ds.catalog.exists_in(id.as_str(), version) {
                    let resolved = selection.method(id).unwrap_or_else(|e| {
                        panic!("method {id} failed on {version} {launcher:?} {loader:?}: {e}")
                    });
                    RuntimeMethodSignature::from_str(&resolved.descriptor).unwrap_or_else(|e| {
                        panic!(
                            "invalid JNI method descriptor for {id} on {version} {launcher:?} {loader:?}: {e}"
                        )
                    });
                    methods += 1;
                } else {
                    assert!(matches!(
                        selection.method(id),
                        Err(ResolveError::AbsentInVersion { .. })
                    ));
                    assert_eq!(resolve_method_mapping_opt(selection, id.as_str()), Ok(None));
                    absent_scoped += 1;
                }
            }

            // Expected per-version counts from spec/integration/symbols.md.
            match version {
                "1.21" => {
                    assert_eq!((classes, fields, methods), (77, 89, 175));
                    assert_eq!(absent_scoped, 12); // 2 classes + 10 methods (1.21.11-only)
                }
                "1.21.11" => {
                    assert_eq!((classes, fields, methods), (79, 89, 177));
                    assert_eq!(absent_scoped, 8); // 8 methods (1.21-only)
                }
                other => panic!("unexpected version {other}"),
            }

            // Verify all 5 version-specific-type symbols classify cleanly on every configuration.
            let fall = resolve_field_mapping(selection, SYM_ENTITY_FALL_DISTANCE).unwrap();
            let fov = resolve_method_mapping(selection, SYM_GAME_RENDERER_GET_FOV).unwrap();
            let cd = resolve_method_mapping(selection, SYM_ITEM_COOLDOWNS_GET_PERCENT).unwrap();
            let y_rot =
                resolve_method_mapping(selection, SYM_MOVE_ENTITY_PACKET_GET_Y_ROT).unwrap();
            let x_rot =
                resolve_method_mapping(selection, SYM_MOVE_ENTITY_PACKET_GET_X_ROT).unwrap();

            match version {
                "1.21" => {
                    assert_eq!(
                        classify_fall_distance(&fall).unwrap(),
                        FallDistanceType::Float
                    );
                    assert_eq!(
                        classify_get_fov(selection, &fov).unwrap(),
                        FovReturnType::Double
                    );
                    assert_eq!(
                        classify_cooldown_percent(selection, &cd).unwrap(),
                        CooldownPercentArg::Item
                    );
                    assert_eq!(
                        classify_move_entity_rot(SYM_MOVE_ENTITY_PACKET_GET_Y_ROT, &y_rot).unwrap(),
                        MoveEntityRotType::Byte
                    );
                    assert_eq!(
                        classify_move_entity_rot(SYM_MOVE_ENTITY_PACKET_GET_X_ROT, &x_rot).unwrap(),
                        MoveEntityRotType::Byte
                    );
                }
                "1.21.11" => {
                    assert_eq!(
                        classify_fall_distance(&fall).unwrap(),
                        FallDistanceType::Double
                    );
                    assert_eq!(
                        classify_get_fov(selection, &fov).unwrap(),
                        FovReturnType::Float
                    );
                    assert_eq!(
                        classify_cooldown_percent(selection, &cd).unwrap(),
                        CooldownPercentArg::ItemStack
                    );
                    assert_eq!(
                        classify_move_entity_rot(SYM_MOVE_ENTITY_PACKET_GET_Y_ROT, &y_rot).unwrap(),
                        MoveEntityRotType::Float
                    );
                    assert_eq!(
                        classify_move_entity_rot(SYM_MOVE_ENTITY_PACKET_GET_X_ROT, &x_rot).unwrap(),
                        MoveEntityRotType::Float
                    );
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn signature_and_symbol_checks_fail_explicitly_on_mismatch_or_unknown_symbol() {
        let ds = dataset().unwrap();
        let sel121 = ds.select("1.21", Launcher::Standard, Loader::None).unwrap();

        // Unknown symbol fails with ResolveError::UnknownSymbol.
        assert!(matches!(
            resolve_class_mapping(sel121, "minecraft.does_not_exist"),
            Err(BridgeError::Mapping {
                ref symbol,
                source: ResolveError::UnknownSymbol(_)
            }) if symbol == "minecraft.does_not_exist"
        ));
        assert!(matches!(
            resolve_field_mapping_opt(sel121, "minecraft.client.does_not_exist"),
            Err(BridgeError::Mapping {
                source: ResolveError::UnknownSymbol(_),
                ..
            })
        ));
        assert!(matches!(
            resolve_method_mapping_opt(sel121, "minecraft.client.does_not_exist"),
            Err(BridgeError::Mapping {
                source: ResolveError::UnknownSymbol(_),
                ..
            })
        ));

        // Scoped symbol from 1.21.11 fails on required lookup in 1.21, succeeds as None on opt.
        assert!(matches!(
            resolve_class_mapping(sel121, "minecraft.position_move_rotation"),
            Err(BridgeError::Mapping {
                source: ResolveError::AbsentInVersion { .. },
                ..
            })
        ));
        assert_eq!(
            resolve_class_mapping_opt(sel121, "minecraft.position_move_rotation"),
            Ok(None)
        );
        assert!(matches!(
            resolve_method_mapping(sel121, "minecraft.set_entity_motion_packet.get_movement"),
            Err(BridgeError::Mapping {
                source: ResolveError::AbsentInVersion { .. },
                ..
            })
        ));
        assert_eq!(
            resolve_method_mapping_opt(sel121, "minecraft.set_entity_motion_packet.get_movement"),
            Ok(None)
        );

        // Field & method expectation validation rejects wrong type, arity, return, or static flag.
        assert!(matches!(
            validate_field_expectation(
                "minecraft.entity.tick_count",
                false,
                JavaType::Primitive(Primitive::Int),
                ExpectedField::instance(JavaType::Primitive(Primitive::Float)),
            ),
            Err(BridgeError::Mapping {
                source: ResolveError::InvalidData(_),
                ..
            })
        ));
        assert!(matches!(
            validate_field_expectation(
                "minecraft.entity.tick_count",
                false,
                JavaType::Primitive(Primitive::Int),
                ExpectedField::static_field(JavaType::Primitive(Primitive::Int)),
            ),
            Err(BridgeError::Mapping {
                source: ResolveError::InvalidData(_),
                ..
            })
        ));
        assert!(matches!(
            validate_method_expectation(
                "minecraft.entity.get_id",
                false,
                &[],
                ReturnType::Primitive(Primitive::Int),
                ExpectedMethod::instance(
                    &[JavaType::Primitive(Primitive::Int)],
                    ReturnType::Primitive(Primitive::Int)
                ),
            ),
            Err(BridgeError::Mapping {
                source: ResolveError::InvalidData(_),
                ..
            })
        ));
        assert!(matches!(
            validate_method_expectation(
                "minecraft.client.get_instance",
                true,
                &[],
                ReturnType::Object,
                ExpectedMethod::instance(&[], ReturnType::Object),
            ),
            Err(BridgeError::Mapping {
                source: ResolveError::InvalidData(_),
                ..
            })
        ));

        // Version-specific classifiers reject unexpected descriptors or wrong static flag.
        let bad_member = ResolvedMember {
            owner: "x",
            runtime_name: "y",
            descriptor: "I".to_owned(),
            is_static: false,
        };
        assert!(classify_fall_distance(&bad_member).is_err());
        assert!(classify_get_fov(sel121, &bad_member).is_err());
        assert!(classify_cooldown_percent(sel121, &bad_member).is_err());
        assert!(classify_move_entity_rot(SYM_MOVE_ENTITY_PACKET_GET_Y_ROT, &bad_member).is_err());

        let bad_static = ResolvedMember {
            owner: "x",
            runtime_name: "y",
            descriptor: "F".to_owned(),
            is_static: true,
        };
        assert!(classify_fall_distance(&bad_static).is_err());
    }

    #[test]
    fn unpack_packet_degrees_matches_minecraft_mth_unpack_degrees() {
        assert_eq!(unpack_packet_degrees(0), 0.0);
        assert_eq!(unpack_packet_degrees(64), 90.0);
        assert_eq!(unpack_packet_degrees(-64), -90.0);
        assert_eq!(unpack_packet_degrees(-128), -180.0);
        assert_eq!(unpack_packet_degrees(127), 178.59375);
    }
}
