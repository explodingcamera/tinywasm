macro_rules! export {
    ($(#[$meta:meta])* pub unsafe extern "C" fn $name:ident($($args:tt)*) $(-> $result:ty)? $body:block) => {
        $(#[$meta])*
        #[cfg_attr(not(feature = "custom-prefix"), unsafe(no_mangle))]
        #[cfg_attr(feature = "custom-prefix", unsafe(export_name = concat!(env!("TINYWASM_C_API_PREFIX"), stringify!($name))))]
        pub unsafe extern "C" fn $name($($args)*) $(-> $result)? $body
    };
}

// Upcasts keep the same borrowed pointer. Downcasts check the underlying kind.
macro_rules! borrowed_casts {
    ($ty:ty, $up:ident, $down:ident, $up_const:ident, $down_const:ident, $matches:expr) => {
        export! { pub unsafe extern "C" fn $up(value: *mut $ty) -> *mut $ty { value }}
        export! { pub unsafe extern "C" fn $up_const(value: *const $ty) -> *const $ty { value }}
        export! { pub unsafe extern "C" fn $down(value: *mut $ty) -> *mut $ty {
            if unsafe { value.as_ref() }.is_some_and($matches) { value } else { std::ptr::null_mut() }
        }}
        export! { pub unsafe extern "C" fn $down_const(value: *const $ty) -> *const $ty { unsafe { $down(value.cast_mut()) } }}
    };
}
