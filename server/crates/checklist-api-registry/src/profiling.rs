//! Optional operator-gated Linux jemalloc heap profiling (`CL-1020`).
//!
//! Zero runtime overhead when built without `--features jemalloc-profiling`
//! or when the explicit operator runtime gate (`jemalloc_profiling = true`) is off.

use std::path::PathBuf;
use std::sync::Arc;

use crate::metrics::JemallocStats;
use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Serialize;

#[cfg(all(target_os = "linux", feature = "jemalloc-profiling"))]
mod sys {
    use super::JemallocStats;
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::path::Path;

    unsafe extern "C" {
        fn _rjem_mallctl(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> c_int;
    }

    fn read_value<T: Copy + Default>(name: &CStr) -> Result<T, c_int> {
        let mut val = T::default();
        let mut len = std::mem::size_of::<T>();
        // SAFETY: `name` is NUL-terminated and `val` has exact size `len`.
        let rc = unsafe {
            _rjem_mallctl(
                name.as_ptr(),
                (&raw mut val).cast::<c_void>(),
                &raw mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 { Ok(val) } else { Err(rc) }
    }

    fn write_value<T: Copy>(name: &CStr, mut val: T) -> Result<(), c_int> {
        // SAFETY: `name` is NUL-terminated and `val` has exact size `size_of::<T>()`.
        let rc = unsafe {
            _rjem_mallctl(
                name.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                (&raw mut val).cast::<c_void>(),
                std::mem::size_of::<T>(),
            )
        };
        if rc == 0 { Ok(()) } else { Err(rc) }
    }

    pub(super) fn read_stats() -> Result<(bool, JemallocStats), c_int> {
        let _ = write_value(c"epoch", 1_u64);
        let prof_opt: bool = read_value(c"opt.prof").unwrap_or(false);
        let active: bool = if prof_opt {
            read_value(c"prof.active").unwrap_or(false)
        } else {
            false
        };
        let stats = JemallocStats {
            allocated_bytes: read_value::<usize>(c"stats.allocated")? as u64,
            active_bytes: read_value::<usize>(c"stats.active")? as u64,
            resident_bytes: read_value::<usize>(c"stats.resident")? as u64,
            mapped_bytes: read_value::<usize>(c"stats.mapped")? as u64,
            profiling_active: active,
        };
        Ok((prof_opt, stats))
    }

    pub(super) fn set_active(active: bool) -> Result<(), c_int> {
        if !read_value::<bool>(c"opt.prof").unwrap_or(false) {
            return Err(libc_enoent());
        }
        write_value(c"prof.active", active)
    }

    pub(super) fn dump_to(path: &Path) -> Result<(), c_int> {
        if !read_value::<bool>(c"opt.prof").unwrap_or(false) {
            return Err(libc_enoent());
        }
        let raw = path.to_str().ok_or_else(libc_einval)?;
        let cpath = CString::new(raw).map_err(|_| libc_einval())?;
        write_value(c"prof.dump", cpath.as_ptr())
    }

    const fn libc_enoent() -> c_int {
        2
    }

    const fn libc_einval() -> c_int {
        22
    }
}

#[derive(Serialize)]
struct ProfilingReply {
    compiled: bool,
    enabled: bool,
    prof_opt: bool,
    active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    allocated_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resident_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mapped_bytes: Option<u64>,
}

#[cfg(all(target_os = "linux", feature = "jemalloc-profiling"))]
#[derive(Serialize)]
struct DumpReply {
    dumped: bool,
    file: String,
}

/// Runtime operator gate controlling jemalloc heap profiling endpoints.
#[derive(Clone, Default)]
pub struct ProfilingControl {
    enabled: bool,
    profile_dir: Option<Arc<PathBuf>>,
}

impl ProfilingControl {
    pub fn new(enabled: bool, profile_dir: Option<PathBuf>) -> Self {
        Self {
            enabled: Self::compiled() && enabled,
            profile_dir: profile_dir.map(Arc::new),
        }
    }

    pub const fn compiled() -> bool {
        cfg!(all(target_os = "linux", feature = "jemalloc-profiling"))
    }

    pub fn metrics_snapshot(&self) -> Option<JemallocStats> {
        if !self.enabled {
            return None;
        }
        #[cfg(all(target_os = "linux", feature = "jemalloc-profiling"))]
        {
            sys::read_stats().ok().map(|(_, stats)| stats)
        }
        #[cfg(not(all(target_os = "linux", feature = "jemalloc-profiling")))]
        {
            None
        }
    }

    fn status_response(&self) -> Response {
        if !self.enabled {
            return disabled_response();
        }
        #[cfg(all(target_os = "linux", feature = "jemalloc-profiling"))]
        {
            match sys::read_stats() {
                Ok((prof_opt, s)) => json_no_store(
                    StatusCode::OK,
                    &ProfilingReply {
                        compiled: true,
                        enabled: true,
                        prof_opt,
                        active: s.profiling_active,
                        allocated_bytes: Some(s.allocated_bytes),
                        active_bytes: Some(s.active_bytes),
                        resident_bytes: Some(s.resident_bytes),
                        mapped_bytes: Some(s.mapped_bytes),
                    },
                ),
                Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            }
        }
        #[cfg(not(all(target_os = "linux", feature = "jemalloc-profiling")))]
        {
            disabled_response()
        }
    }

    fn set_active_response(&self, active: bool) -> Response {
        if !self.enabled {
            return disabled_response();
        }
        #[cfg(all(target_os = "linux", feature = "jemalloc-profiling"))]
        {
            match sys::set_active(active) {
                Ok(()) => self.status_response(),
                Err(_) => StatusCode::CONFLICT.into_response(),
            }
        }
        #[cfg(not(all(target_os = "linux", feature = "jemalloc-profiling")))]
        {
            let _ = active;
            disabled_response()
        }
    }

    fn dump_response(&self) -> Response {
        if !self.enabled {
            return disabled_response();
        }
        let Some(dir) = self.profile_dir.as_deref() else {
            return disabled_response();
        };
        if !private_dir_ok(dir) {
            return StatusCode::FORBIDDEN.into_response();
        }
        #[cfg(all(target_os = "linux", feature = "jemalloc-profiling"))]
        {
            let name = format!("heap-{}.prof", uuid::Uuid::new_v4());
            let target = dir.join(&name);
            match sys::dump_to(&target) {
                Ok(()) => json_no_store(
                    StatusCode::OK,
                    &DumpReply {
                        dumped: true,
                        file: name,
                    },
                ),
                Err(_) => StatusCode::CONFLICT.into_response(),
            }
        }
        #[cfg(not(all(target_os = "linux", feature = "jemalloc-profiling")))]
        {
            let _ = dir;
            disabled_response()
        }
    }
}

fn private_dir_ok(dir: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.file_type().is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn disabled_response() -> Response {
    json_no_store(
        StatusCode::NOT_IMPLEMENTED,
        &ProfilingReply {
            compiled: ProfilingControl::compiled(),
            enabled: false,
            prof_opt: false,
            active: false,
            allocated_bytes: None,
            active_bytes: None,
            resident_bytes: None,
            mapped_bytes: None,
        },
    )
}

fn json_no_store<T: Serialize>(status: StatusCode, body: &T) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

/// Mount operator-only jemalloc profiling endpoints on the loopback operator router.
pub fn routes(control: ProfilingControl) -> Router {
    Router::new()
        .route(
            "/profiling/jemalloc",
            get(status_handler).head(method_not_allowed),
        )
        .route("/profiling/jemalloc/activate", post(activate_handler))
        .route("/profiling/jemalloc/deactivate", post(deactivate_handler))
        .route("/profiling/jemalloc/dump", post(dump_handler))
        .with_state(control)
}

async fn method_not_allowed() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn status_handler(State(control): State<ProfilingControl>) -> Response {
    control.status_response()
}

async fn activate_handler(State(control): State<ProfilingControl>) -> Response {
    control.set_active_response(true)
}

async fn deactivate_handler(State(control): State<ProfilingControl>) -> Response {
    control.set_active_response(false)
}

async fn dump_handler(State(control): State<ProfilingControl>) -> Response {
    control.dump_response()
}
