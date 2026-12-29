use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
};
use serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
    SerializeTuple, SerializeTupleStruct, SerializeTupleVariant,
};

use crate::error::{Error, Result};
use crate::value::{ObjectIter, Value, ValueType};
use crate::vm::Context;

/// Default maximum container nesting depth when deserializing from `ucode` values.
/// Prevents stack overflow on cyclic `ucode` arrays or objects.
pub const DEFAULT_MAX_DEPTH: usize = 128;

/// Serialize a Rust value directly into a `ucode` [`Value`].
pub fn to_value<'a, T: Serialize + ?Sized>(ctx: &'a Context<'_>, value: &T) -> Result<Value<'a>> {
    to_value_raw(ctx.vm_ptr, value)
}

pub(crate) fn to_value_raw<'vm, T: Serialize + ?Sized>(
    vm_ptr: *mut ucode_sys::uc_vm_t,
    value: &T,
) -> Result<Value<'vm>> {
    value.serialize(Serializer {
        vm_ptr,
        _marker: std::marker::PhantomData,
    })
}

/// Deserialize a Rust value directly from a `ucode` [`Value`] using [`DEFAULT_MAX_DEPTH`].
pub fn from_value<T: DeserializeOwned>(value: &Value<'_>) -> Result<T> {
    from_value_with_max_depth(value, DEFAULT_MAX_DEPTH)
}

/// Deserialize a Rust value directly from a `ucode` [`Value`] with a custom recursion depth limit.
pub fn from_value_with_max_depth<T: DeserializeOwned>(
    value: &Value<'_>,
    max_depth: usize,
) -> Result<T> {
    T::deserialize(Deserializer {
        value,
        remaining_depth: max_depth,
    })
}

// ============================================================================
// Serializer
// ============================================================================

struct Serializer<'vm> {
    vm_ptr: *mut ucode_sys::uc_vm_t,
    _marker: std::marker::PhantomData<&'vm ()>,
}

impl<'vm> Serializer<'vm> {
    fn null(&self) -> Value<'vm> {
        unsafe { Value::from_owned(self.vm_ptr, std::ptr::null_mut()) }
    }

    fn bool(&self, b: bool) -> Value<'vm> {
        unsafe { Value::from_owned(self.vm_ptr, ucode_sys::ucv_boolean_new(b)) }
    }

    fn i64(&self, n: i64) -> Value<'vm> {
        unsafe { Value::from_owned(self.vm_ptr, ucode_sys::ucv_int64_new(n)) }
    }

    fn u64(&self, n: u64) -> Value<'vm> {
        unsafe { Value::from_owned(self.vm_ptr, ucode_sys::ucv_uint64_new(n)) }
    }

    fn f64(&self, n: f64) -> Value<'vm> {
        unsafe { Value::from_owned(self.vm_ptr, ucode_sys::ucv_double_new(n)) }
    }

    fn string(&self, s: &str) -> Value<'vm> {
        self.bytes(s.as_bytes())
    }

    fn bytes(&self, b: &[u8]) -> Value<'vm> {
        unsafe {
            Value::from_owned(
                self.vm_ptr,
                ucode_sys::ucv_string_new_length(b.as_ptr() as *const libc::c_char, b.len()),
            )
        }
    }

    fn array(&self) -> Value<'vm> {
        unsafe { Value::from_owned(self.vm_ptr, ucode_sys::ucv_array_new(self.vm_ptr)) }
    }

    fn array_with_capacity(&self, len: usize) -> Value<'vm> {
        unsafe {
            Value::from_owned(
                self.vm_ptr,
                ucode_sys::ucv_array_new_length(self.vm_ptr, len),
            )
        }
    }

    fn object(&self) -> Value<'vm> {
        unsafe { Value::from_owned(self.vm_ptr, ucode_sys::ucv_object_new(self.vm_ptr)) }
    }

    fn object_with_capacity(&self, size: usize) -> Value<'vm> {
        unsafe {
            Value::from_owned(
                self.vm_ptr,
                ucode_sys::uc_shim_object_new_size(self.vm_ptr, size),
            )
        }
    }
}

impl<'vm> ser::Serializer for Serializer<'vm> {
    type Ok = Value<'vm>;
    type Error = Error;

    type SerializeSeq = SeqSerializer<'vm>;
    type SerializeTuple = SeqSerializer<'vm>;
    type SerializeTupleStruct = SeqSerializer<'vm>;
    type SerializeTupleVariant = TupleVariantSerializer<'vm>;
    type SerializeMap = MapSerializer<'vm>;
    type SerializeStruct = StructSerializer<'vm>;
    type SerializeStructVariant = StructVariantSerializer<'vm>;

    fn serialize_bool(self, v: bool) -> Result<Value<'vm>> {
        Ok(self.bool(v))
    }

    fn serialize_i8(self, v: i8) -> Result<Value<'vm>> {
        Ok(self.i64(v as i64))
    }

    fn serialize_i16(self, v: i16) -> Result<Value<'vm>> {
        Ok(self.i64(v as i64))
    }

    fn serialize_i32(self, v: i32) -> Result<Value<'vm>> {
        Ok(self.i64(v as i64))
    }

    fn serialize_i64(self, v: i64) -> Result<Value<'vm>> {
        Ok(self.i64(v))
    }

    fn serialize_u8(self, v: u8) -> Result<Value<'vm>> {
        Ok(self.u64(v as u64))
    }

    fn serialize_u16(self, v: u16) -> Result<Value<'vm>> {
        Ok(self.u64(v as u64))
    }

    fn serialize_u32(self, v: u32) -> Result<Value<'vm>> {
        Ok(self.u64(v as u64))
    }

    fn serialize_u64(self, v: u64) -> Result<Value<'vm>> {
        Ok(self.u64(v))
    }

    fn serialize_f32(self, v: f32) -> Result<Value<'vm>> {
        Ok(self.f64(v as f64))
    }

    fn serialize_f64(self, v: f64) -> Result<Value<'vm>> {
        Ok(self.f64(v))
    }

    fn serialize_char(self, v: char) -> Result<Value<'vm>> {
        let mut buf = [0u8; 4];
        Ok(self.string(v.encode_utf8(&mut buf)))
    }

    fn serialize_str(self, v: &str) -> Result<Value<'vm>> {
        Ok(self.string(v))
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<Value<'vm>> {
        Ok(self.bytes(v))
    }

    fn serialize_none(self) -> Result<Value<'vm>> {
        Ok(self.null())
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Value<'vm>> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<Value<'vm>> {
        Ok(self.null())
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<Value<'vm>> {
        Ok(self.null())
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<Value<'vm>> {
        Ok(self.string(variant))
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<Value<'vm>> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Value<'vm>> {
        let obj = self.object_with_capacity(1);
        let v = value.serialize(self)?;
        obj.object_set(variant, v);
        Ok(obj)
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq> {
        let arr = match len {
            Some(n) => self.array_with_capacity(n),
            None => self.array(),
        };
        Ok(SeqSerializer {
            vm_ptr: self.vm_ptr,
            arr,
        })
    }

    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant> {
        let arr = self.array_with_capacity(len);
        Ok(TupleVariantSerializer {
            vm_ptr: self.vm_ptr,
            variant,
            arr,
        })
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap> {
        let obj = match len {
            Some(n) => self.object_with_capacity(n),
            None => self.object(),
        };
        Ok(MapSerializer {
            vm_ptr: self.vm_ptr,
            obj,
            next_key: None,
        })
    }

    fn serialize_struct(self, _name: &'static str, len: usize) -> Result<Self::SerializeStruct> {
        let obj = self.object_with_capacity(len);
        Ok(StructSerializer {
            vm_ptr: self.vm_ptr,
            obj,
        })
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant> {
        let obj = self.object_with_capacity(len);
        Ok(StructVariantSerializer {
            vm_ptr: self.vm_ptr,
            variant,
            obj,
        })
    }
}

struct SeqSerializer<'vm> {
    vm_ptr: *mut ucode_sys::uc_vm_t,
    arr: Value<'vm>,
}

impl<'vm> SerializeSeq for SeqSerializer<'vm> {
    type Ok = Value<'vm>;
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        let v = to_value_raw(self.vm_ptr, value)?;
        self.arr.array_push(v);
        Ok(())
    }

    fn end(self) -> Result<Value<'vm>> {
        Ok(self.arr)
    }
}

impl<'vm> SerializeTuple for SeqSerializer<'vm> {
    type Ok = Value<'vm>;
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        SerializeSeq::serialize_element(self, value)
    }

    fn end(self) -> Result<Value<'vm>> {
        Ok(self.arr)
    }
}

impl<'vm> SerializeTupleStruct for SeqSerializer<'vm> {
    type Ok = Value<'vm>;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        SerializeSeq::serialize_element(self, value)
    }

    fn end(self) -> Result<Value<'vm>> {
        Ok(self.arr)
    }
}

struct TupleVariantSerializer<'vm> {
    vm_ptr: *mut ucode_sys::uc_vm_t,
    variant: &'static str,
    arr: Value<'vm>,
}

impl<'vm> SerializeTupleVariant for TupleVariantSerializer<'vm> {
    type Ok = Value<'vm>;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        let v = to_value_raw(self.vm_ptr, value)?;
        self.arr.array_push(v);
        Ok(())
    }

    fn end(self) -> Result<Value<'vm>> {
        let outer = unsafe {
            Value::from_owned(
                self.vm_ptr,
                ucode_sys::uc_shim_object_new_size(self.vm_ptr, 1),
            )
        };
        outer.object_set(self.variant, self.arr);
        Ok(outer)
    }
}

struct MapSerializer<'vm> {
    vm_ptr: *mut ucode_sys::uc_vm_t,
    obj: Value<'vm>,
    next_key: Option<Value<'vm>>,
}

impl<'vm> SerializeMap for MapSerializer<'vm> {
    type Ok = Value<'vm>;
    type Error = Error;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<()> {
        let k = to_value_raw(self.vm_ptr, key)?;
        self.next_key = Some(k);
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        let key = self
            .next_key
            .take()
            .ok_or_else(|| Error::Serde("serialize_value called before serialize_key".into()))?;
        let val = to_value_raw(self.vm_ptr, value)?;
        key.assert_same_vm(self.vm_ptr);
        val.assert_same_vm(self.vm_ptr);
        unsafe {
            let key_raw = key.into_raw();
            let val_raw = val.into_raw();
            let ok = ucode_sys::uc_shim_object_set(self.obj.as_raw(), key_raw, val_raw);
            if !ok {
                ucode_sys::ucv_put(key_raw);
                ucode_sys::ucv_put(val_raw);
                return Err(Error::Serde("failed to insert key into ucode object".into()));
            }
        }
        Ok(())
    }

    fn end(self) -> Result<Value<'vm>> {
        Ok(self.obj)
    }
}

struct StructSerializer<'vm> {
    vm_ptr: *mut ucode_sys::uc_vm_t,
    obj: Value<'vm>,
}

impl<'vm> SerializeStruct for StructSerializer<'vm> {
    type Ok = Value<'vm>;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<()> {
        let v = to_value_raw(self.vm_ptr, value)?;
        self.obj.object_set(key, v);
        Ok(())
    }

    fn end(self) -> Result<Value<'vm>> {
        Ok(self.obj)
    }
}

struct StructVariantSerializer<'vm> {
    vm_ptr: *mut ucode_sys::uc_vm_t,
    variant: &'static str,
    obj: Value<'vm>,
}

impl<'vm> SerializeStructVariant for StructVariantSerializer<'vm> {
    type Ok = Value<'vm>;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<()> {
        let v = to_value_raw(self.vm_ptr, value)?;
        self.obj.object_set(key, v);
        Ok(())
    }

    fn end(self) -> Result<Value<'vm>> {
        let outer = unsafe {
            Value::from_owned(
                self.vm_ptr,
                ucode_sys::uc_shim_object_new_size(self.vm_ptr, 1),
            )
        };
        outer.object_set(self.variant, self.obj);
        Ok(outer)
    }
}

// ============================================================================
// Deserializer
// ============================================================================

struct Deserializer<'a, 'vm> {
    value: &'a Value<'vm>,
    remaining_depth: usize,
}

impl<'a, 'vm> Deserializer<'a, 'vm> {
    fn next_depth(&self) -> Result<usize> {
        self.remaining_depth
            .checked_sub(1)
            .ok_or(Error::RecursionLimit)
    }
}

impl<'de, 'a, 'vm> de::Deserializer<'de> for Deserializer<'a, 'vm> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value.kind() {
            ValueType::Null => visitor.visit_unit(),
            ValueType::Boolean => visitor.visit_bool(self.value.as_bool().unwrap()),
            ValueType::Integer => {
                if self.value.is_u64() {
                    visitor.visit_u64(self.value.as_u64().unwrap())
                } else {
                    visitor.visit_i64(self.value.as_i64().unwrap())
                }
            }
            ValueType::Double => visitor.visit_f64(self.value.as_f64().unwrap()),
            ValueType::String => {
                let bytes = self.value.as_bytes().unwrap();
                match std::str::from_utf8(bytes) {
                    Ok(s) => visitor.visit_str(s),
                    Err(_) => visitor.visit_bytes(bytes),
                }
            }
            ValueType::Array => {
                let next_depth = self.next_depth()?;
                let len = self.value.array_len().unwrap();
                visitor.visit_seq(ArraySeqAccess {
                    arr: self.value,
                    index: 0,
                    len,
                    remaining_depth: next_depth,
                })
            }
            ValueType::Object => {
                let next_depth = self.next_depth()?;
                let iter = self
                    .value
                    .object_iter()
                    .ok_or_else(|| Error::Serde("failed to iterate ucode object".into()))?;
                visitor.visit_map(ObjectMapAccess {
                    iter,
                    current_val: None,
                    remaining_depth: next_depth,
                })
            }
            _ => Err(Error::Serde(format!(
                "cannot deserialize ucode value of type `{}`",
                self.value.type_name()
            ))),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        if self.value.is_null() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        if let Some(bytes) = self.value.as_bytes() {
            // Fast path for binary ucode strings (e.g. serde_bytes).
            visitor.visit_bytes(bytes)
        } else {
            self.deserialize_any(visitor)
        }
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        if let Some(bytes) = self.value.as_bytes() {
            visitor.visit_byte_buf(bytes.to_vec())
        } else {
            self.deserialize_any(visitor)
        }
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_f64(visitor)
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value.kind() {
            ValueType::Double => visitor.visit_f64(self.value.as_f64().unwrap()),
            ValueType::Integer => {
                if self.value.is_u64() {
                    visitor.visit_f64(self.value.as_u64().unwrap() as f64)
                } else {
                    visitor.visit_f64(self.value.as_i64().unwrap() as f64)
                }
            }
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        match self.value.kind() {
            ValueType::String => {
                let s = self
                    .value
                    .as_str()
                    .ok_or_else(|| Error::Serde("enum variant name is not valid UTF-8".into()))?;
                visitor.visit_enum(de::value::StrDeserializer::<Error>::new(s))
            }
            ValueType::Object => {
                let next_depth = self.next_depth()?;
                let mut iter = self
                    .value
                    .object_iter()
                    .ok_or_else(|| Error::Serde("failed to iterate ucode object".into()))?;
                let (key, val) = iter.next().ok_or_else(|| {
                    Error::Serde("expected single-entry object for enum variant, got empty object".into())
                })?;
                if iter.next().is_some() {
                    return Err(Error::Serde(
                        "expected single-entry object for enum variant, got multiple keys".into(),
                    ));
                }
                visitor.visit_enum(ObjectEnumAccess {
                    key,
                    val,
                    remaining_depth: next_depth,
                })
            }
            _ => Err(Error::Serde(format!(
                "expected string or object for enum, got `{}`",
                self.value.type_name()
            ))),
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 char str string
        unit unit_struct seq tuple tuple_struct map struct identifier ignored_any
    }
}

struct ArraySeqAccess<'a, 'vm> {
    arr: &'a Value<'vm>,
    index: usize,
    len: usize,
    remaining_depth: usize,
}

impl<'de, 'a, 'vm> SeqAccess<'de> for ArraySeqAccess<'a, 'vm> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>> {
        if self.index >= self.len {
            return Ok(None);
        }
        let elem = self.arr.array_get(self.index).unwrap();
        self.index += 1;
        seed.deserialize(Deserializer {
            value: &elem,
            remaining_depth: self.remaining_depth,
        })
        .map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.len.saturating_sub(self.index))
    }
}

struct ObjectMapAccess<'a, 'vm> {
    iter: ObjectIter<'a, 'vm>,
    current_val: Option<Value<'vm>>,
    remaining_depth: usize,
}

impl<'de, 'a, 'vm> MapAccess<'de> for ObjectMapAccess<'a, 'vm> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>> {
        match self.iter.next() {
            Some((k, v)) => {
                self.current_val = Some(v);
                seed.deserialize(Deserializer {
                    value: &k,
                    remaining_depth: self.remaining_depth,
                })
                .map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value> {
        let val = self
            .current_val
            .take()
            .ok_or_else(|| Error::Serde("next_value_seed called before next_key_seed".into()))?;
        seed.deserialize(Deserializer {
            value: &val,
            remaining_depth: self.remaining_depth,
        })
    }
}

struct ObjectEnumAccess<'vm> {
    key: Value<'vm>,
    val: Value<'vm>,
    remaining_depth: usize,
}

impl<'de, 'vm> EnumAccess<'de> for ObjectEnumAccess<'vm> {
    type Error = Error;
    type Variant = ObjectVariantAccess<'vm>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant)> {
        let variant = seed.deserialize(Deserializer {
            value: &self.key,
            remaining_depth: self.remaining_depth,
        })?;
        Ok((
            variant,
            ObjectVariantAccess {
                val: self.val,
                remaining_depth: self.remaining_depth,
            },
        ))
    }
}

struct ObjectVariantAccess<'vm> {
    val: Value<'vm>,
    remaining_depth: usize,
}

impl<'de, 'vm> VariantAccess<'de> for ObjectVariantAccess<'vm> {
    type Error = Error;

    fn unit_variant(self) -> Result<()> {
        if self.val.is_null() {
            Ok(())
        } else {
            Err(Error::Serde("expected null for unit variant".into()))
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value> {
        seed.deserialize(Deserializer {
            value: &self.val,
            remaining_depth: self.remaining_depth,
        })
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value> {
        de::Deserializer::deserialize_seq(
            Deserializer {
                value: &self.val,
                remaining_depth: self.remaining_depth,
            },
            visitor,
        )
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        de::Deserializer::deserialize_map(
            Deserializer {
                value: &self.val,
                remaining_depth: self.remaining_depth,
            },
            visitor,
        )
    }
}
