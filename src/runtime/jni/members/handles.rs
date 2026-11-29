use super::signature_mismatch;
use crate::Result;
use jvm_link::jni::{
    ids::{JFieldID, JMethodID, JStaticFieldID, JStaticMethodID},
    signature::{JavaType, ReturnType},
};

/// Expected shape of a Java field, verified before any JNI lookup or access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExpectedField {
    pub(crate) is_static: bool,
    pub(crate) ty: JavaType,
}

impl ExpectedField {
    pub(crate) const fn instance(ty: JavaType) -> Self {
        Self {
            is_static: false,
            ty,
        }
    }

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
    pub(crate) const fn instance(args: &'a [JavaType], ret: ReturnType) -> Self {
        Self {
            is_static: false,
            args,
            ret,
        }
    }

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

/// Resolved, signature-checked field metadata returned from [`super::MemberCache`].
#[derive(Debug)]
pub(crate) struct ResolvedField {
    pub(crate) owner_runtime: &'static str,
    pub(crate) handle: FieldHandle,
    pub(crate) ty: JavaType,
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

/// Resolved, signature-checked method metadata returned from [`super::MemberCache`].
#[derive(Debug)]
pub(crate) struct ResolvedMethod {
    pub(crate) owner_runtime: &'static str,
    pub(crate) handle: MethodHandle,
    pub(crate) args: Vec<JavaType>,
    pub(crate) ret: ReturnType,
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
