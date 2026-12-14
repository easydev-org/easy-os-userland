//! easyos-netlib: thin re-export shim so  builds smoltcp + deps to rlibs
//! for the easyos userland (no_std, x86_64-unknown-none). netstack_rs links
//! against the produced smoltcp rlib; the kernel has zero net code.
#![no_std]
pub use smoltcp;
pub use miniz_oxide;
