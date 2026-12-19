//! Build-time HLSL compiler. ferro-ui embeds the resulting blobs, so launching it does not load or run D3DCompiler.

#[cfg(windows)]
mod imp {
    use std::ffi::{CString, c_void};
    use std::path::{Path, PathBuf};

    type Hresult = i32;
    type Hmodule = *mut c_void;

    type D3dCompile = unsafe extern "system" fn(
        *const c_void,
        usize,
        *const i8,
        *const c_void,
        *const c_void,
        *const i8,
        *const i8,
        u32,
        u32,
        *mut *mut Blob,
        *mut *mut Blob,
    ) -> Hresult;

    #[repr(C)]
    struct Blob {
        vtable: *const BlobVtbl,
    }

    #[repr(C)]
    struct BlobVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut Blob) -> u32,
        get_buffer_pointer: unsafe extern "system" fn(*mut Blob) -> *const c_void,
        get_buffer_size: unsafe extern "system" fn(*mut Blob) -> usize,
    }

    unsafe extern "system" {
        fn LoadLibraryA(name: *const i8) -> Hmodule;
        fn GetProcAddress(module: Hmodule, name: *const i8) -> *const c_void;
    }

    struct OwnedBlob(*mut Blob);

    impl OwnedBlob {
        fn bytes(&self) -> Vec<u8> {
            unsafe {
                let vtable = (*self.0).vtable;
                let ptr = ((*vtable).get_buffer_pointer)(self.0) as *const u8;
                let len = ((*vtable).get_buffer_size)(self.0);
                std::slice::from_raw_parts(ptr, len).to_vec()
            }
        }
    }

    impl Drop for OwnedBlob {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { ((*(*self.0).vtable).release)(self.0) };
            }
        }
    }

    fn compile(compile_fn: D3dCompile, source: &[u8], entry: &str, target: &str) -> Result<Vec<u8>, String> {
        let entry_c = CString::new(entry).unwrap();
        let target = CString::new(target).unwrap();
        let name = CString::new("shaders.hlsl").unwrap();
        let mut code = std::ptr::null_mut();
        let mut errors = std::ptr::null_mut();
        let hr = unsafe {
            compile_fn(
                source.as_ptr().cast(),
                source.len(),
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                entry_c.as_ptr(),
                target.as_ptr(),
                1 << 15,
                0,
                &mut code,
                &mut errors,
            )
        };
        let errors = OwnedBlob(errors);
        if hr < 0 {
            let detail = if errors.0.is_null() { format!("HRESULT {hr:#x}") } else { String::from_utf8_lossy(&errors.bytes()).trim_end_matches('\0').to_string() };
            return Err(format!("{entry}: {detail}"));
        }
        let code = OwnedBlob(code);
        if code.0.is_null() {
            return Err(format!("{entry}: compiler returned no blob"));
        }
        Ok(code.bytes())
    }

    fn load_compiler() -> Result<D3dCompile, String> {
        let dll = CString::new("d3dcompiler_47.dll").unwrap();
        let compile_name = CString::new("D3DCompile").unwrap();
        unsafe {
            let module = LoadLibraryA(dll.as_ptr());
            if module.is_null() {
                return Err("d3dcompiler_47.dll not found".into());
            }
            let proc = GetProcAddress(module, compile_name.as_ptr());
            if proc.is_null() {
                return Err("D3DCompile not found in d3dcompiler_47.dll".into());
            }
            Ok(std::mem::transmute::<*const c_void, D3dCompile>(proc))
        }
    }

    pub fn real_main() -> Result<(), String> {
        let mut args = std::env::args_os().skip(1);
        let source = PathBuf::from(args.next().ok_or("usage: ferro-shaderc <shaders.hlsl> <out-dir>")?);
        let out_dir = PathBuf::from(args.next().ok_or("usage: ferro-shaderc <shaders.hlsl> <out-dir>")?);
        let source_text = std::fs::read(&source).map_err(|e| format!("reading {}: {e}", source.display()))?;
        let compile_fn = load_compiler()?;

        std::fs::create_dir_all(&out_dir).map_err(|e| format!("creating {}: {e}", out_dir.display()))?;
        for (entry, target, file) in [("vs_main", "vs_5_0", "vs.bin"), ("ps_main", "ps_5_0", "ps.bin")] {
            let blob = compile(compile_fn, &source_text, entry, target)?;
            let out: &Path = &out_dir.join(file);
            std::fs::write(out, blob).map_err(|e| format!("writing {}: {e}", out.display()))?;
        }
        println!("compiled {} into {}", source.display(), out_dir.display());
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn compiles_hlsl_to_non_empty_bytecode() {
            let source = br#"float4 ps_main() : SV_TARGET { return float4(1, 0, 0, 1); }"#;
            let blob = compile(load_compiler().unwrap(), source, "ps_main", "ps_5_0").unwrap();
            assert!(blob.len() > 100);
            assert!(blob.windows(4).any(|b| b == b"DXBC"));
        }
    }

}

#[cfg(windows)]
fn main() -> Result<(), String> {
    imp::real_main()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("ferro-shaderc compiles HLSL with Windows D3DCompiler; the macOS shader pipeline (Metal) is a deferred port stream");
    std::process::exit(1);
}
