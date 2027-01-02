//! Files a program makes only for the drag (WinBox: `%TEMP%\wbAF13.tmp\name`). It may delete them as soon as `Drop`
//! returns, so they are not left to the background copier: Windows' own folder target saves them before that.
use std::path::{Path, PathBuf};
use windows::{core::*, Win32::{System::Com::IDataObject, UI::Shell::IDataObjectAsyncCapability}};

/// `paths` may be gone once `Drop` has returned: they are in the temporary folder, and the source is neither a file
/// manager (those give shell items as well) nor one that says it waits for a transfer in the background.
pub(super) fn gone_after_drop(o: &IDataObject, paths: &[PathBuf]) -> bool {
    in_folder(paths, &std::env::temp_dir()) && !super::fileop::has_format(o, w!("Shell IDList Array")) && !waits(o)
}

fn waits(o: &IDataObject) -> bool {
    o.cast::<IDataObjectAsyncCapability>().is_ok_and(|c| unsafe { c.GetAsyncMode() }.is_ok_and(|on| on.as_bool()))
}

/// Any of `paths` is below `dir`. Resolved first: either side can be a short 8.3 name.
fn in_folder(paths: &[PathBuf], dir: &Path) -> bool {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let dir = real(dir);
    paths.iter().any(|p| real(p).starts_with(&dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{drop_util::{drop_virtual_folder, hdrop_paths}, fileop::paste_data_object};
    use windows::Win32::{Foundation::*, System::{Com::*, DataExchange::RegisterClipboardFormatW, Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock}, Ole::*, SystemServices::MODIFIERKEYS_FLAGS}, UI::Shell::*};

    /// A drag source with these formats, each in global memory.
    #[implement(IDataObject)]
    struct Source(Vec<(u16, Vec<u8>)>);

    impl Source_Impl {
        fn find(&self, f: *const FORMATETC) -> Option<&Vec<u8>> {
            let f = unsafe { &*f };
            if f.tymed & TYMED_HGLOBAL.0 as u32 == 0 { return None; }
            self.0.iter().find(|(cf, _)| *cf == f.cfFormat).map(|(_, b)| b)
        }
    }

    impl IDataObject_Impl for Source_Impl {
        fn GetData(&self, f: *const FORMATETC) -> Result<STGMEDIUM> {
            let b = self.find(f).ok_or_else(|| Error::from(DV_E_FORMATETC))?;
            unsafe {
                let hg = GlobalAlloc(GMEM_MOVEABLE, b.len())?;
                std::ptr::copy_nonoverlapping(b.as_ptr(), GlobalLock(hg) as *mut u8, b.len());
                let _ = GlobalUnlock(hg);
                Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: hg }, pUnkForRelease: std::mem::ManuallyDrop::new(None) })
            }
        }
        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> { Err(E_NOTIMPL.into()) }
        fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT { if self.find(f).is_some() { S_OK } else { DV_E_FORMATETC } }
        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
            unsafe { if !out.is_null() { (*out).ptd = std::ptr::null_mut(); } }
            DATA_S_SAMEFORMATETC
        }
        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> { Err(E_NOTIMPL.into()) }
        fn EnumFormatEtc(&self, dir: u32) -> Result<IEnumFORMATETC> {
            if dir != DATADIR_GET.0 as u32 { return Err(E_NOTIMPL.into()); }
            let all: Vec<_> = self.0.iter().map(|(cf, _)| FORMATETC { cfFormat: *cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }).collect();
            unsafe { SHCreateStdEnumFmtEtc(&all) }
        }
        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<'_, IAdviseSink>) -> Result<u32> { Err(OLE_E_ADVISENOTSUPPORTED.into()) }
        fn DUnadvise(&self, _: u32) -> Result<()> { Err(OLE_E_ADVISENOTSUPPORTED.into()) }
        fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> { Err(OLE_E_ADVISENOTSUPPORTED.into()) }
    }

    fn format(name: PCWSTR) -> u16 { unsafe { RegisterClipboardFormatW(name) as u16 } }
    fn bytes<T>(v: &T) -> &[u8] { unsafe { std::slice::from_raw_parts(v as *const T as *const u8, size_of::<T>()) } }
    fn wide(s: &str) -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() }

    /// What WinBox offers: the path of a file it has just written, and that it would like it moved.
    fn temp_file(p: &Path, more: Option<u16>) -> IDataObject {
        let mut b = bytes(&DROPFILES { pFiles: size_of::<DROPFILES>() as u32, fWide: TRUE, ..Default::default() }).to_vec();
        b.extend(wide(&format!("{}\0\0", p.display())));
        let mut all = vec![(CF_HDROP.0, b), (format(w!("Preferred DropEffect")), DROPEFFECT_MOVE.0.to_le_bytes().to_vec())];
        all.extend(more.map(|cf| (cf, vec![0; 4])));
        Source(all).into()
    }

    /// What a browser offers for its address: the address, and a shortcut file that exists only in memory.
    fn address() -> IDataObject {
        let body = b"[InternetShortcut]\r\nURL=https://example.com/\r\n".to_vec();
        let mut fd = FILEDESCRIPTORW { dwFlags: FD_FILESIZE.0 as u32, nFileSizeLow: body.len() as u32, ..Default::default() };
        let mut name = [0u16; 260];
        for (to, from) in name.iter_mut().zip("Example.url".encode_utf16()) { *to = from; }
        fd.cFileName = name;
        let group = [&1u32.to_le_bytes()[..], bytes(&fd)].concat();
        Source(vec![(format(w!("UniformResourceLocatorW")), wide("https://example.com/\0")), (format(w!("FileGroupDescriptorW")), group), (format(w!("FileContents")), body)]).into()
    }

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rx-drop-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("to")).unwrap();
        d
    }

    /// `f` on a thread of its own: a drop that puts up a menu would wait for a person for ever.
    fn in_time(f: impl FnOnce() + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            unsafe { let _ = OleInitialize(None); }
            f();
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(20)).expect("the drop failed, or waits for an answer");
    }

    #[test]
    fn a_file_made_for_the_drag_is_saved_before_drop_returns() {
        in_time(|| {
            let d = folder("temp");
            let (src, to) = (d.join("comments.rsc"), d.join("to"));
            std::fs::write(&src, b"/ip address").unwrap();
            let o = temp_file(&src, None);
            assert!(gone_after_drop(&o, &hdrop_paths(&o).unwrap()));
            drop_virtual_folder(0, &o, &to, POINTL::default(), MODIFIERKEYS_FLAGS(0), DROPEFFECT_COPY | DROPEFFECT_MOVE).unwrap();
            let _ = std::fs::remove_file(&src); // the source cleans up at once
            assert_eq!(std::fs::read(to.join("comments.rsc")).unwrap(), b"/ip address");
            let _ = std::fs::remove_dir_all(&d);
        });
    }

    #[test]
    fn files_of_a_file_manager_or_outside_temp_stay_in_the_background() {
        let d = folder("manager");
        let src = d.join("a.txt");
        std::fs::write(&src, b"a").unwrap();
        let one = std::slice::from_ref(&src);
        assert!(!gone_after_drop(&temp_file(&src, Some(format(w!("Shell IDList Array")))), one));
        assert!(!gone_after_drop(&temp_file(&src, None), &[PathBuf::from(r"C:\Windows\win.ini")]));
        assert!(in_folder(one, &std::env::temp_dir()));
        assert!(!in_folder(one, &d.join("to")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_address_from_a_browser_becomes_a_shortcut_without_a_menu() {
        in_time(|| {
            let d = folder("address");
            let to = d.join("to");
            let eff = drop_virtual_folder(0, &address(), &to, POINTL::default(), MODIFIERKEYS_FLAGS(0), DROPEFFECT_COPY | DROPEFFECT_LINK).unwrap();
            assert_eq!(eff, DROPEFFECT_COPY);
            assert!(std::fs::read_to_string(to.join("Example.url")).unwrap().contains("URL=https://example.com/"));
            let _ = std::fs::remove_dir_all(&d);
        });
    }

    #[test]
    fn pasting_a_file_without_a_preferred_effect_shows_no_menu() {
        in_time(|| {
            let d = folder("paste");
            let to = d.join("to");
            assert!(paste_data_object(HWND::default(), &address(), &to).unwrap());
            assert!(to.join("Example.url").is_file());
            let _ = std::fs::remove_dir_all(&d);
        });
    }
}
