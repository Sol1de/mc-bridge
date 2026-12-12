use crate::{
    BridgeError, Result, Vec3,
    runtime::{
        jni::members::{ExpectedField, ExpectedMethod, MemberCache},
        probe::{jstr, map_local_jni_error, msig},
    },
};
use jvm_link::jni::{
    Env,
    objects::{JObject, JObjectArray, JString, JValue, JValueOwned},
    signature::{JavaType, Primitive, ReturnType},
    sys::jvalue,
};
use std::ffi::CStr;

pub(crate) struct Mapped<'env, 'local> {
    pub(crate) env: &'env mut Env<'local>,
    pub(crate) members: &'env MemberCache,
}

macro_rules! readers {
    ($($name:ident, $read:ident, $primitive:ident, $convert:ident, $ty:ty);* $(;)?) => {
        $(
            pub(crate) fn $name(&mut self, object: &JObject<'_>, symbol: &str) -> Result<$ty> {
                self.$read(object, symbol, Primitive::$primitive)?
                    .$convert().map_err(|error| map_local_jni_error(self.env, error))
            }
        )*
    };
}

impl<'local> Mapped<'_, 'local> {
    pub(crate) fn frame<T>(
        &mut self,
        capacity: usize,
        operation: impl FnOnce(&mut Mapped<'_, '_>) -> Result<T>,
    ) -> Result<T> {
        let members = self.members;
        self.env
            .with_local_frame(capacity, |env| Ok(operation(&mut Mapped { env, members })))
            .map_err(|error| map_local_jni_error(self.env, error))?
    }

    pub(crate) fn construct(
        &mut self,
        symbol: &str,
        args: &[JavaType],
        values: &[jvalue],
    ) -> Result<JObject<'local>> {
        let method = self.members.method(
            self.env,
            symbol,
            ExpectedMethod::instance(args, ReturnType::Primitive(Primitive::Void)),
        )?;
        let owner = self.members.method_owner_class(self.env, &method)?;
        let result = unsafe {
            self.env
                .new_object_unchecked(&owner, method.instance_id(symbol)?, values)
        };
        self.env.delete_local_ref(owner);
        result.map_err(|error| map_local_jni_error(self.env, error))
    }

    pub(crate) fn same_object(
        &mut self,
        first: &JObject<'_>,
        second: &JObject<'_>,
    ) -> Result<bool> {
        self.env
            .is_same_object(first, second)
            .map_err(|error| map_local_jni_error(self.env, error))
    }

    pub(crate) fn is_instance(&mut self, object: &JObject<'_>, symbol: &str) -> Result<bool> {
        let class = self.members.class(self.env, symbol)?;
        let result = self.env.is_instance_of(object, &class);
        self.env.delete_local_ref(class);
        result.map_err(|error| map_local_jni_error(self.env, error))
    }

    pub(crate) fn each(
        &mut self,
        iterable: &JObject<'_>,
        capacity: usize,
        mut visit: impl FnMut(&mut Mapped<'_, '_>, &JObject<'_>) -> Result<()>,
    ) -> Result<()> {
        let iterator = self.external_object(iterable, c"iterator", "()Ljava/util/Iterator;")?;
        while self
            .external(&iterator, c"hasNext", "()Z")?
            .z()
            .map_err(|error| map_local_jni_error(self.env, error))?
        {
            self.frame(capacity, |game| {
                let item = game.external_object(&iterator, c"next", "()Ljava/lang/Object;")?;
                visit(game, &item)
            })?;
        }
        Ok(())
    }

    pub(crate) fn client(&mut self) -> Result<JObject<'local>> {
        let symbol = "minecraft.client.get_instance";
        let client = self
            .call_static(symbol, &[], ReturnType::Object, &[])?
            .l()
            .map_err(|error| map_local_jni_error(self.env, error))?;
        require_object(&client, symbol)?;
        Ok(client)
    }

    pub(crate) fn on_game_thread(&mut self, client: &JObject<'_>) -> Result<bool> {
        self.call_bool(client, "minecraft.blockable_event_loop.is_same_thread")
    }

    pub(crate) fn execute(&mut self, client: &JObject<'_>, task: &JObject<'_>) -> Result<()> {
        let symbol = "minecraft.blockable_event_loop.execute";
        // 1.8 to 1.8.9 `addScheduledTask` returns a `ListenableFuture` the bridge does not use.
        let void = self.members.returns_void(symbol)?;
        let ret = if void {
            ReturnType::Primitive(Primitive::Void)
        } else {
            ReturnType::Object
        };
        let value = self.call(
            client,
            symbol,
            &[JavaType::Object],
            ret,
            &[JValue::from(task).as_jni()],
        )?;
        if !void {
            let future = value
                .l()
                .map_err(|error| map_local_jni_error(self.env, error))?;
            self.env.delete_local_ref(future);
        }
        Ok(())
    }

    pub(crate) fn call(
        &mut self,
        object: &JObject<'_>,
        symbol: &str,
        args: &[JavaType],
        ret: ReturnType,
        values: &[jvalue],
    ) -> Result<JValueOwned<'local>> {
        require_object(object, symbol)?;
        let method = self
            .members
            .method(self.env, symbol, ExpectedMethod::instance(args, ret))?;
        // Internal callers use the receiver and arguments of the catalog signature above.
        unsafe {
            self.env
                .call_method_unchecked(object, method.instance_id(symbol)?, ret, values)
        }
        .map_err(|error| map_local_jni_error(self.env, error))
    }

    pub(crate) fn call_object(
        &mut self,
        object: &JObject<'_>,
        symbol: &str,
    ) -> Result<JObject<'local>> {
        self.call_object_args(object, symbol, &[], &[])
    }

    pub(crate) fn call_object_args<const N: usize>(
        &mut self,
        object: &JObject<'_>,
        symbol: &str,
        types: &[JavaType; N],
        args: &[JValue<'_>; N],
    ) -> Result<JObject<'local>> {
        self.call(
            object,
            symbol,
            types,
            ReturnType::Object,
            &args.each_ref().map(JValue::as_jni),
        )?
        .l()
        .map_err(|error| map_local_jni_error(self.env, error))
    }

    pub(crate) fn call_static(
        &mut self,
        symbol: &str,
        args: &[JavaType],
        ret: ReturnType,
        values: &[jvalue],
    ) -> Result<JValueOwned<'local>> {
        let method =
            self.members
                .method(self.env, symbol, ExpectedMethod::static_method(args, ret))?;
        let owner = self.members.method_owner_class(self.env, &method)?;
        let result = unsafe {
            self.env
                .call_static_method_unchecked(&owner, method.static_id(symbol)?, ret, values)
        };
        self.env.delete_local_ref(owner);
        result.map_err(|error| map_local_jni_error(self.env, error))
    }

    pub(crate) fn external(
        &mut self,
        object: &JObject<'_>,
        name: &'static CStr,
        signature: &str,
    ) -> Result<JValueOwned<'local>> {
        require_object(object, name.to_str().expect("ASCII method name"))?;
        self.env
            .call_method(object, jstr(name), msig(signature).method_signature(), &[])
            .map_err(|error| map_local_jni_error(self.env, error))
    }

    pub(crate) fn string(&mut self, object: JObject<'local>) -> Result<String> {
        let value = self
            .env
            .cast_local::<JString>(object)
            .map_err(|error| map_local_jni_error(self.env, error))?;
        let result = value.try_to_string(self.env);
        self.env.delete_local_ref(value);
        result.map_err(|error| map_local_jni_error(self.env, error))
    }

    pub(crate) fn vec3(&mut self, object: &JObject<'_>) -> Result<Vec3> {
        Ok(Vec3 {
            x: self.field_double(object, "minecraft.vec3.x")?,
            y: self.field_double(object, "minecraft.vec3.y")?,
            z: self.field_double(object, "minecraft.vec3.z")?,
        })
    }

    pub(crate) fn external_object(
        &mut self,
        object: &JObject<'_>,
        name: &'static CStr,
        signature: &str,
    ) -> Result<JObject<'local>> {
        self.external(object, name, signature)?
            .l()
            .map_err(|error| map_local_jni_error(self.env, error))
    }

    fn call_primitive(
        &mut self,
        object: &JObject<'_>,
        symbol: &str,
        primitive: Primitive,
    ) -> Result<JValueOwned<'local>> {
        self.call(object, symbol, &[], ReturnType::Primitive(primitive), &[])
    }

    pub(crate) fn field_object(
        &mut self,
        object: &JObject<'_>,
        symbol: &str,
    ) -> Result<JObject<'local>> {
        self.field_reference(object, symbol, JavaType::Object)
    }

    pub(crate) fn field_reference(
        &mut self,
        object: &JObject<'_>,
        symbol: &str,
        ty: JavaType,
    ) -> Result<JObject<'local>> {
        self.read_field(object, symbol, ty, ReturnType::Object)?
            .l()
            .map_err(|error| map_local_jni_error(self.env, error))
    }

    /// Minecraft 1.7.10 to 1.8.9: MCP fields replace many accessors (`spec/catalog.md`).
    pub(crate) fn legacy(&self) -> bool {
        self.members.is_symbol_in_version("minecraft.entity.pos_x")
    }

    pub(crate) fn has(&self, symbol: &str) -> bool {
        self.members.is_symbol_in_version(symbol)
    }

    pub(crate) fn static_object(&mut self, symbol: &str) -> Result<JObject<'local>> {
        self.static_reference(symbol, JavaType::Object)
    }

    /// Element `index` of the static object array `symbol`, or null when out of bounds.
    pub(crate) fn static_array_element(
        &mut self,
        symbol: &str,
        index: i32,
    ) -> Result<JObject<'local>> {
        let array = self.static_reference(symbol, JavaType::Array)?;
        require_object(&array, symbol)?;
        let array = self
            .env
            .cast_local::<JObjectArray>(array)
            .map_err(|error| map_local_jni_error(self.env, error))?;
        let length = array
            .len(self.env)
            .map_err(|error| map_local_jni_error(self.env, error))?;
        let element = if usize::try_from(index).is_ok_and(|index| index < length) {
            array.get_element(self.env, index as usize)
        } else {
            Ok(JObject::null())
        };
        self.env.delete_local_ref(array);
        element.map_err(|error| map_local_jni_error(self.env, error))
    }

    fn static_reference(&mut self, symbol: &str, ty: JavaType) -> Result<JObject<'local>> {
        let field = self
            .members
            .field(self.env, symbol, ExpectedField::static_field(ty))?;
        let owner = self.members.field_owner_class(self.env, &field)?;
        let result = unsafe {
            self.env
                .get_static_field_unchecked(&owner, field.static_id(symbol)?, ty)
        };
        self.env.delete_local_ref(owner);
        result
            .and_then(JValueOwned::l)
            .map_err(|error| map_local_jni_error(self.env, error))
    }

    pub(crate) fn set_key_down(&mut self, key: &JObject<'_>, down: bool) -> Result<()> {
        let symbol = "minecraft.key_mapping.set_down";
        require_object(key, symbol)?;
        let ret = ReturnType::Primitive(Primitive::Void);
        let method = self.members.method(
            self.env,
            symbol,
            ExpectedMethod::instance(&[JavaType::Primitive(Primitive::Boolean)], ret),
        )?;
        let owner = self.members.method_owner_class(self.env, &method)?;
        // ToggleKeyMapping interprets virtual setDown as a physical event in toggle mode.
        let result = unsafe {
            self.env.call_nonvirtual_method_unchecked(
                key,
                &owner,
                method.instance_id(symbol)?,
                ret,
                &[JValue::from(down).as_jni()],
            )
        };
        self.env.delete_local_ref(owner);
        result.map_err(|error| map_local_jni_error(self.env, error))?;
        Ok(())
    }

    fn field_primitive(
        &mut self,
        object: &JObject<'_>,
        symbol: &str,
        primitive: Primitive,
    ) -> Result<JValueOwned<'local>> {
        self.read_field(
            object,
            symbol,
            JavaType::Primitive(primitive),
            ReturnType::Primitive(primitive),
        )
    }

    fn read_field(
        &mut self,
        object: &JObject<'_>,
        symbol: &str,
        ty: JavaType,
        ret: ReturnType,
    ) -> Result<JValueOwned<'local>> {
        require_object(object, symbol)?;
        let field = self
            .members
            .field(self.env, symbol, ExpectedField::instance(ty))?;
        unsafe {
            self.env
                .get_field_unchecked(object, field.instance_id(symbol)?, ret)
        }
        .map_err(|error| map_local_jni_error(self.env, error))
    }

    pub(crate) fn write_fields<const N: usize>(
        &mut self,
        object: &JObject<'_>,
        primitive: Primitive,
        writes: [(&str, JValue<'_>); N],
    ) -> Result<()> {
        self.write_typed_fields(object, JavaType::Primitive(primitive), writes)
    }

    pub(crate) fn write_typed_fields<const N: usize>(
        &mut self,
        object: &JObject<'_>,
        ty: JavaType,
        writes: [(&str, JValue<'_>); N],
    ) -> Result<()> {
        let mut fields = Vec::with_capacity(N);
        for (symbol, value) in writes {
            require_object(object, symbol)?;
            let field = self
                .members
                .field(self.env, symbol, ExpectedField::instance(ty))?;
            fields.push((field.instance_id(symbol)?, value));
        }
        for (field, value) in fields {
            unsafe { self.env.set_field_unchecked(object, field, value) }
                .map_err(|error| map_local_jni_error(self.env, error))?;
        }
        Ok(())
    }

    readers! {
        call_bool, call_primitive, Boolean, z, bool;
        call_byte, call_primitive, Byte, b, i8;
        call_short, call_primitive, Short, s, i16;
        call_int, call_primitive, Int, i, i32;
        call_float, call_primitive, Float, f, f32;
        call_double, call_primitive, Double, d, f64;
        call_long, call_primitive, Long, j, i64;
        field_bool, field_primitive, Boolean, z, bool;
        field_int, field_primitive, Int, i, i32;
        field_float, field_primitive, Float, f, f32;
        field_double, field_primitive, Double, d, f64;
    }
}

fn require_object(object: &JObject<'_>, symbol: &str) -> Result<()> {
    if object.is_null() {
        return Err(BridgeError::Jvm {
            message: format!("null receiver for {symbol}"),
        });
    }
    Ok(())
}
