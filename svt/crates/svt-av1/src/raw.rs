//! The only module that calls SVT-AV1 (AGENTS.md: `unsafe` lives here and in the generated
//! bindings). These functions are crate-internal and rely on `lib.rs` for three preconditions it
//! upholds before every call: every plane holds `stride * rows` samples (`Encoder::send` checks the
//! visible samples and copies a plane whose last row is short into a full-stride buffer); 10-bit
//! planes are `u16` buffers viewed as bytes, so they keep the 2-byte alignment the library's
//! `uint16_t` reads need; and `send`/`packet`/`send_eos` run only after `init` succeeded.
#![allow(unsafe_code)]

use std::ffi::CString;
use std::ptr::{self, NonNull};
use std::sync::{Mutex, PoisonError};

use craft_svt_av1_sys as sys;

use crate::SvtError;

/// The library's encoder handle and the configuration it was created with.
pub(crate) struct Handle {
    component: NonNull<sys::EbComponentType>,
    config: Box<sys::EbSvtAv1EncConfiguration>,
    initialised: bool,
    /// Declared last, so it is released only after `Drop for Handle` has destroyed the encoder.
    _slot: Slot,
}

// SAFETY: an SVT-AV1 encoder handle is not tied to the thread that created it; the library guards
// its own worker threads. `Handle` has no shared references, so moving it between threads is sound.
// It is not `Sync`: every call takes `&mut self`.
unsafe impl Send for Handle {}

/// One packet copied out of the library's buffer.
pub(crate) struct RawPacket {
    pub data: Vec<u8>,
    pub pts: i64,
    pub key: bool,
    pub eos: bool,
}

/// Whether an encoder handle exists in this process, from before its first native call until it
/// is destroyed. SVT-AV1's init rewrites process-wide CPU dispatch tables without atomics while any
/// running encoder's workers read them, so encoders may not overlap (upstream issue, B107).
static LIVE: Mutex<bool> = Mutex::new(false);

/// The process's one encoder slot. Taken before the first native call of a new encoder, and
/// released when dropped: on any error return, on unwind, or after the encoder is destroyed.
struct Slot(());

impl Slot {
    fn take() -> Result<Slot, SvtError> {
        let mut live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
        if *live {
            return Err(SvtError::Busy);
        }
        *live = true;
        Ok(Slot(()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        *LIVE.lock().unwrap_or_else(PoisonError::into_inner) = false;
    }
}

// ZERO-VALID: every struct in the generated bindings holds only integers, floats, `bool`s, raw
// pointers, arrays of these, nested such structs and newtype enums over integers
// (`--newtype-enum`); none holds a reference, `NonNull` or non-nullable function pointer. So
// all-zero bytes are a valid value of each (0, `false`, null), as for the C callers that memset them.

/// A zeroed configuration, which `svt_av1_enc_init_handle` then fills with the library defaults.
fn zeroed_config() -> Box<sys::EbSvtAv1EncConfiguration> {
    // SAFETY: all-zero bytes are a valid `EbSvtAv1EncConfiguration` (ZERO-VALID above).
    unsafe { Box::<sys::EbSvtAv1EncConfiguration>::new_zeroed().assume_init() }
}

/// A zeroed buffer header (null buffers, no flags) for the caller to fill in.
fn zeroed_header() -> sys::EbBufferHeaderType {
    // SAFETY: all-zero bytes are a valid `EbBufferHeaderType` (ZERO-VALID above).
    unsafe { std::mem::zeroed() }
}

fn check(call: &'static str, code: sys::EbErrorType) -> Result<(), SvtError> {
    if code == sys::EbErrorType::EB_ErrorNone { Ok(()) } else { Err(SvtError::Library { call, code: i64::from(code.0) }) }
}

impl Handle {
    /// Takes the process's encoder slot ([`SvtError::Busy`] if another encoder holds it), then
    /// creates a handle and loads the library defaults into its configuration.
    pub(crate) fn new() -> Result<Handle, SvtError> {
        let slot = Slot::take()?;
        let mut config = zeroed_config();
        let mut component: *mut sys::EbComponentType = ptr::null_mut();
        // SAFETY: both pointers are valid for writes; the library fills `component` and the defaults.
        let code = unsafe { sys::svt_av1_enc_init_handle(&mut component, &mut *config) };
        check("svt_av1_enc_init_handle", code)?;
        let component = NonNull::new(component)
            .ok_or(SvtError::Library { call: "svt_av1_enc_init_handle", code: i64::from(sys::EbErrorType::EB_ErrorInsufficientResources.0) })?;
        Ok(Handle { component, config, initialised: false, _slot: slot })
    }

    /// Sets one option by the library's own name (`preset`, `crf`, `keyint`, ...), so the library
    /// validates and stores it.
    pub(crate) fn set(&mut self, name: &'static str, value: &str) -> Result<(), SvtError> {
        let bad = || SvtError::InvalidConfig(format!("{name}={value}"));
        let c_name = CString::new(name).map_err(|_| bad())?;
        let c_value = CString::new(value).map_err(|_| bad())?;
        // SAFETY: the configuration is owned and live; both strings are NUL-terminated and outlive the call.
        let code = unsafe { sys::svt_av1_enc_parse_parameter(&mut *self.config, c_name.as_ptr(), c_value.as_ptr()) };
        check("svt_av1_enc_parse_parameter", code).map_err(|_| bad())
    }

    /// Allows `send(.., key: true)` to place a key frame (CRF only; the library rejects it with VBR).
    pub(crate) fn set_force_key_frames(&mut self, on: bool) {
        self.config.force_key_frames = on;
    }

    /// Copies the configuration into the encoder and allocates it.
    pub(crate) fn init(&mut self) -> Result<(), SvtError> {
        // SAFETY: the handle came from init_handle and the configuration is live; the library copies it.
        let code = unsafe { sys::svt_av1_enc_set_parameter(self.component.as_ptr(), &mut *self.config) };
        check("svt_av1_enc_set_parameter", code)?;
        // A failed init can still hold allocations only `svt_av1_enc_deinit` frees, so Drop
        // deinitialises once init has been attempted.
        self.initialised = true;
        // SAFETY: the handle is configured and has not been initialised yet, and it holds the
        // process's encoder slot, so no other encoder's workers read the dispatch tables this writes.
        let code = unsafe { sys::svt_av1_enc_init(self.component.as_ptr()) };
        check("svt_av1_enc_init", code)
    }

    /// The sequence header OBU(s), copied.
    pub(crate) fn stream_header(&mut self) -> Result<Vec<u8>, SvtError> {
        let mut header: *mut sys::EbBufferHeaderType = ptr::null_mut();
        // SAFETY: the encoder is initialised; `header` is valid for the library to write a pointer into.
        let code = unsafe { sys::svt_av1_enc_stream_header(self.component.as_ptr(), &mut header) };
        check("svt_av1_enc_stream_header", code)?;
        // SAFETY: on success `header` is null or points at a buffer the library owns until it is released.
        let bytes = unsafe { header.as_ref() }.map(copy_out).unwrap_or_default();
        if !header.is_null() {
            // SAFETY: `header` came from svt_av1_enc_stream_header and is released exactly once.
            unsafe { sys::svt_av1_enc_stream_header_release(header) };
        }
        Ok(bytes)
    }

    /// Sends one 4:2:0 picture. `planes` hold 8-bit samples, or 16-bit little-endian samples as bytes
    /// for 10-bit input (each such plane 2-byte aligned); `strides` are in samples. The caller has checked every plane is long enough
    /// for the configured size; the library copies the picture before it returns.
    pub(crate) fn send(&mut self, planes: [&[u8]; 3], strides: [u32; 3], pts: i64, key: bool) -> Result<(), SvtError> {
        // The library takes `*mut` but only reads input planes.
        let mut io = sys::EbSvtIOFormat {
            luma: planes[0].as_ptr().cast_mut(),
            cb: planes[1].as_ptr().cast_mut(),
            cr: planes[2].as_ptr().cast_mut(),
            y_stride: strides[0],
            cb_stride: strides[1],
            cr_stride: strides[2],
        };
        let total: usize = planes.iter().map(|p| p.len()).sum();
        let mut header = sys::EbBufferHeaderType {
            size: size_of::<sys::EbBufferHeaderType>() as u32,
            p_buffer: (&raw mut io).cast(),
            n_filled_len: u32::try_from(total).map_err(|_| SvtError::InvalidFrame("picture larger than 4 GiB".into()))?,
            pts,
            pic_type: if key { sys::EbAv1PictureType::EB_AV1_KEY_PICTURE } else { sys::EbAv1PictureType::EB_AV1_INVALID_PICTURE },
            ..zeroed_header()
        };
        // SAFETY: the encoder is initialised; `header` and `io` live on this frame for the whole call,
        // the planes are long enough for the configured size and 10-bit planes are 2-byte aligned
        // (both upheld by the caller), and the library
        // copies them before returning.
        let code = unsafe { sys::svt_av1_enc_send_picture(self.component.as_ptr(), &mut header) };
        if code == sys::EbErrorType::EB_NoErrorFrameSkipped {
            return Ok(());
        }
        check("svt_av1_enc_send_picture", code)
    }

    /// Signals the end of input.
    pub(crate) fn send_eos(&mut self) -> Result<(), SvtError> {
        let mut header = sys::EbBufferHeaderType {
            size: size_of::<sys::EbBufferHeaderType>() as u32,
            flags: sys::EB_BUFFERFLAG_EOS,
            pic_type: sys::EbAv1PictureType::EB_AV1_INVALID_PICTURE,
            ..zeroed_header()
        };
        // SAFETY: the encoder is initialised; an EOS header carries no picture buffer.
        let code = unsafe { sys::svt_av1_enc_send_picture(self.component.as_ptr(), &mut header) };
        check("svt_av1_enc_send_picture(eos)", code)
    }

    /// Takes the next packet, or `None` when none is ready. After `send_eos` (`done`), it waits
    /// for the next packet instead.
    pub(crate) fn packet(&mut self, done: bool) -> Result<Option<RawPacket>, SvtError> {
        let mut out: *mut sys::EbBufferHeaderType = ptr::null_mut();
        // SAFETY: the encoder is initialised; `out` is valid for the library to write a pointer into.
        let code = unsafe { sys::svt_av1_enc_get_packet(self.component.as_ptr(), &mut out, u8::from(done)) };
        if code == sys::EbErrorType::EB_NoErrorEmptyQueue {
            return Ok(None);
        }
        // SAFETY: `out` is null or points at a packet the library lent us (even with an error
        // code); it stays valid until it is released below.
        let Some(buffer) = (unsafe { out.as_ref() }) else {
            check("svt_av1_enc_get_packet", code)?;
            return Ok(None);
        };
        if code != sys::EbErrorType::EB_ErrorNone {
            // SAFETY: `out` came from svt_av1_enc_get_packet and is released exactly once; `buffer` is not used after.
            unsafe { sys::svt_av1_enc_release_out_buffer(&mut out) };
            return check("svt_av1_enc_get_packet", code).map(|()| None);
        }
        let packet = RawPacket {
            data: copy_out(buffer),
            pts: buffer.pts,
            key: buffer.pic_type == sys::EbAv1PictureType::EB_AV1_KEY_PICTURE,
            eos: buffer.flags & sys::EB_BUFFERFLAG_EOS != 0,
        };
        let error = buffer.flags & sys::EB_BUFFERFLAG_ERROR_MASK != 0;
        // SAFETY: `out` came from svt_av1_enc_get_packet and is released exactly once; `buffer` is not used after.
        unsafe { sys::svt_av1_enc_release_out_buffer(&mut out) };
        if error {
            return Err(SvtError::Library { call: "svt_av1_enc_get_packet(flags)", code: i64::from(sys::EbErrorType::EB_ErrorUndefined.0) });
        }
        Ok(Some(packet))
    }
}

/// Copies the filled bytes of a library buffer.
fn copy_out(buffer: &sys::EbBufferHeaderType) -> Vec<u8> {
    if buffer.p_buffer.is_null() || buffer.n_filled_len == 0 {
        return Vec::new();
    }
    // SAFETY: the library guarantees `p_buffer` holds `n_filled_len` initialised bytes while the
    // buffer is held, and the caller releases it only after this copy.
    unsafe { std::slice::from_raw_parts(buffer.p_buffer, buffer.n_filled_len as usize) }.to_vec()
}

impl Drop for Handle {
    fn drop(&mut self) {
        if self.initialised {
            // SAFETY: the encoder was initialised and is deinitialised once, here.
            unsafe { sys::svt_av1_enc_deinit(self.component.as_ptr()) };
        }
        // SAFETY: the handle came from init_handle and is destroyed once, here; nothing uses it after.
        unsafe { sys::svt_av1_enc_deinit_handle(self.component.as_ptr()) };
        // `_slot` drops after this: destroying the handle joined the workers, so the next encoder
        // may initialise.
    }
}
