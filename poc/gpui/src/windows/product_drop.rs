//! Windows OLE file drops for the product Dock. GPUI 0.2.2 dereferences the
//! CF_HDROP handle as a pointer to a handle, so the Dock installs its own target.

use std::cell::RefCell;
use std::mem::size_of;
use std::path::Path;

use windows::core::{implement, Ref, Result};
use windows::Win32::Foundation::{HGLOBAL, HWND, POINTL};
use windows::Win32::System::Com::{
    IDataObject, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP,
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::DROPFILES;

pub fn is_supported_source(path: &Path) -> bool {
    path.is_absolute()
        && (path.is_dir()
            || (path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    ["lnk", "url", "exe"]
                        .iter()
                        .any(|kind| extension.eq_ignore_ascii_case(kind))
                })
                && path.is_file()))
}

struct DropMedium(STGMEDIUM);

impl Drop for DropMedium {
    fn drop(&mut self) {
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

struct LockedGlobal(HGLOBAL);

impl Drop for LockedGlobal {
    fn drop(&mut self) {
        let _ = unsafe { GlobalUnlock(self.0) };
    }
}

/// 解析 CF_HDROP 里的全部路径（Shell 顺序）。
///
/// 上限 64 个：设置窗口的批处理最多 20 个槽位/成员，超出部分不应变成
/// 无界工作；调用方拿到完整批次后自行决定接受或整批拒绝。
fn unicode_files(medium: &STGMEDIUM) -> Option<Vec<String>> {
    if medium.tymed != TYMED_HGLOBAL.0 as u32 {
        return None;
    }
    let handle = unsafe { medium.u.hGlobal };
    let size = unsafe { GlobalSize(handle) };
    let header_size = size_of::<DROPFILES>();
    if size < header_size {
        return None;
    }
    let address = unsafe { GlobalLock(handle) }.cast::<u8>();
    if address.is_null() {
        return None;
    }
    let _lock = LockedGlobal(handle);
    let header = unsafe { address.cast::<DROPFILES>().read_unaligned() };
    let start = header.pFiles as usize;
    if !header.fWide.as_bool() || start < header_size || start >= size {
        return None;
    }
    const MAX_PATHS: usize = 64;
    // A Windows path has at most 32,767 UTF-16 units; bound the whole list too.
    let units = ((size - start) / 2).min(32_769 * MAX_PATHS);
    let data = unsafe { std::slice::from_raw_parts(address.add(start), units * 2) };
    let mut paths = Vec::new();
    let mut current = Vec::new();
    for pair in data.chunks_exact(2) {
        let unit = u16::from_le_bytes([pair[0], pair[1]]);
        if unit == 0 {
            if current.is_empty() {
                break;
            }
            paths.push(String::from_utf16(&current).ok()?);
            current.clear();
            if paths.len() >= MAX_PATHS {
                break;
            }
        } else {
            current.push(unit);
        }
    }
    (!paths.is_empty() && current.is_empty()).then_some(paths)
}

fn source(data: Ref<'_, IDataObject>) -> Option<Vec<String>> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let medium = DropMedium(unsafe { data.ok().ok()?.GetData(&format) }.ok()?);
    let paths = unicode_files(&medium.0)?;
    paths
        .iter()
        .all(|path| is_supported_source(Path::new(path)))
        .then_some(paths)
}

#[implement(IDropTarget)]
struct ProductDropTarget {
    source: RefCell<Option<Vec<String>>>,
    callback: RefCell<Box<dyn FnMut(&[String], POINTL, bool) -> bool>>,
    reject_source: RefCell<Box<dyn Fn()>>,
}

impl ProductDropTarget {
    fn report_effect(
        &self,
        source: Option<&[String]>,
        point: POINTL,
        commit: bool,
        effect: *mut DROPEFFECT,
    ) {
        let Some(effect) = (unsafe { effect.as_mut() }) else {
            return;
        };
        let accepts_copy = effect.0 & DROPEFFECT_COPY.0 != 0;
        *effect = DROPEFFECT_NONE;
        let Some(paths) = source.filter(|_| accepts_copy) else {
            if commit {
                (self.reject_source.borrow())();
            }
            return;
        };
        if self
            .callback
            .try_borrow_mut()
            .is_ok_and(|mut callback| callback(paths, point, commit))
        {
            *effect = DROPEFFECT_COPY;
        }
    }
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for ProductDropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let source = source(data);
        self.report_effect(source.as_deref(), *point, false, effect);
        *self.source.borrow_mut() = source;
        Ok(())
    }

    fn DragOver(
        &self,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let source = self.source.borrow_mut().take();
        self.report_effect(source.as_deref(), *point, false, effect);
        *self.source.borrow_mut() = source;
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        *self.source.borrow_mut() = None;
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        *self.source.borrow_mut() = None;
        let source = source(data);
        self.report_effect(source.as_deref(), *point, true, effect);
        Ok(())
    }
}

/// Lives with the Dock root on the same OLE thread as its Windows window.
pub struct DropRegistration(HWND);

/// Dock 的既有契约：一次只接收一个目标到空槽。多文件批只在设置窗口使用。
fn single_only(
    mut callback: impl FnMut(&str, POINTL, bool) -> bool + 'static,
) -> impl FnMut(&[String], POINTL, bool) -> bool + 'static {
    move |paths, point, commit| match paths {
        [path] => callback(path, point, commit),
        _ => false,
    }
}

impl DropRegistration {
    /// Dock 入口：仍然只接受一个目标，行为不变。
    pub fn install(
        hwnd: isize,
        callback: impl FnMut(&str, POINTL, bool) -> bool + 'static,
        reject_source: impl Fn() + 'static,
    ) -> Result<Self> {
        Self::install_batch(hwnd, single_only(callback), reject_source)
    }

    /// 设置窗口的批路径入口：按 Shell 顺序交付整批路径，由回调整批接受或拒绝。
    pub fn install_batch(
        hwnd: isize,
        callback: impl FnMut(&[String], POINTL, bool) -> bool + 'static,
        reject_source: impl Fn() + 'static,
    ) -> Result<Self> {
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        let target: IDropTarget = ProductDropTarget {
            source: RefCell::new(None),
            callback: RefCell::new(Box::new(callback)),
            reject_source: RefCell::new(Box::new(reject_source)),
        }
        .into();
        unsafe {
            // GPUI may or may not have registered its own target on this HWND;
            // a missing previous registration is not an error for us.
            let _ = RevokeDragDrop(hwnd);
            RegisterDragDrop(hwnd, &target)?;
        }
        Ok(Self(hwnd))
    }
}

impl Drop for DropRegistration {
    fn drop(&mut self) {
        let _ = unsafe { RevokeDragDrop(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::os::windows::ffi::OsStrExt;
    use std::rc::Rc;
    use windows::core::PCWSTR;
    use windows::Win32::System::Com::IBindCtx;
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize, DROPEFFECT_MOVE};
    use windows::Win32::UI::Shell::{
        ILFindLastID, ILFree, IShellFolder, SHBindToParent, SHParseDisplayName,
    };

    fn shell_files(paths: &[&Path]) -> IDataObject {
        let mut items = Vec::new();
        for path in paths {
            let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            let mut item = std::ptr::null_mut();
            unsafe {
                SHParseDisplayName(PCWSTR(name.as_ptr()), None::<&IBindCtx>, &mut item, 0, None)
            }
            .unwrap();
            items.push(item.cast_const());
        }
        let folder: IShellFolder = unsafe { SHBindToParent(items[0], None) }.unwrap();
        let children: Vec<_> = items
            .iter()
            .map(|item| unsafe { ILFindLastID(*item).cast_const() })
            .collect();
        let object = unsafe { folder.GetUIObjectOf(HWND::default(), &children, None) };
        for item in items {
            unsafe { ILFree(Some(item)) };
        }
        object.unwrap()
    }

    #[test]
    fn supported_sources_are_single_absolute_files_or_directories() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.lnk");
        std::fs::write(&file, b"x").unwrap();
        let url = dir.path().join("b.URL");
        std::fs::write(&url, b"x").unwrap();
        let exe = dir.path().join("c.exe");
        std::fs::write(&exe, b"x").unwrap();
        let text = dir.path().join("d.txt");
        std::fs::write(&text, b"x").unwrap();
        assert!(is_supported_source(dir.path()));
        assert!(is_supported_source(&file));
        assert!(is_supported_source(&url));
        assert!(is_supported_source(&exe));
        assert!(!is_supported_source(&text));
        assert!(!is_supported_source(Path::new("relative.lnk")));
        assert!(!is_supported_source(&dir.path().join("missing.lnk")));
    }

    /// 用 IShellLinkW 现造一个临时 .lnk，再用真实 Windows Shell 数据对象
    /// （CF_HDROP）驱动同一个 IDropTarget 实现。
    ///
    /// 边界：这不是 DoDragDrop 的跨进程实体拖拽 —— 那需要一个真实鼠标
    /// 按住并跨窗口移动；本测试只证明「真实 .lnk 的 Shell 数据对象会被
    /// COPY 接收并提交一次」，实体拖放仍待人工验收。
    #[test]
    fn windows_shell_lnk_data_object_is_accepted_with_copy_and_commit() {
        use windows::core::Interface as _;
        use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

        unsafe { OleInitialize(None) }.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target_exe = Path::new(r"C:\Windows\System32\notepad.exe");
        let lnk = dir.path().join("DeepSeek Harness.lnk");
        let link: IShellLinkW = unsafe {
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap()
        };
        let target: Vec<u16> = target_exe.as_os_str().encode_wide().chain([0]).collect();
        unsafe { link.SetPath(PCWSTR(target.as_ptr())) }.unwrap();
        let work: Vec<u16> = dir.path().as_os_str().encode_wide().chain([0]).collect();
        unsafe { link.SetWorkingDirectory(PCWSTR(work.as_ptr())) }.unwrap();
        let persist: IPersistFile = link.cast::<IPersistFile>().unwrap();
        let lnk_wide: Vec<u16> = lnk.as_os_str().encode_wide().chain([0]).collect();
        unsafe { persist.Save(PCWSTR(lnk_wide.as_ptr()), true) }.unwrap();

        let member = crate::services::shortcut_runtime::resolve_member(&lnk.to_string_lossy())
            .expect("production parser must resolve the temporary .lnk");
        assert!(member.source.ends_with("DeepSeek Harness.lnk"));

        let data = shell_files(&[&lnk]);
        let commits = Rc::new(Cell::new(0));
        let commits_in = commits.clone();
        let target: IDropTarget = ProductDropTarget {
            source: RefCell::new(None),
            reject_source: RefCell::new(Box::new(|| {})),
            callback: RefCell::new(Box::new(move |files: &[String], point, commit| {
                assert_eq!(files.len(), 1);
                assert!(files[0].ends_with("DeepSeek Harness.lnk"));
                assert_eq!(point.x, 40);
                if commit {
                    commits_in.set(commits_in.get() + 1);
                }
                true
            })),
        }
        .into();
        let keys = MODIFIERKEYS_FLAGS::default();
        let point = POINTL { x: 40, y: 60 };
        unsafe {
            let mut effect = DROPEFFECT_COPY;
            target.DragEnter(&data, keys, point, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            effect = DROPEFFECT_COPY;
            target.DragOver(keys, point, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            effect = DROPEFFECT_COPY;
            target.Drop(&data, keys, point, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
        }
        assert_eq!(commits.get(), 1);
        drop((target, data));
        unsafe { OleUninitialize() };
    }

    #[test]
    fn windows_shell_drop_respects_source_permissions_hit_and_commit() {
        unsafe { OleInitialize(None) }.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("快捷方式.url");
        let other = dir.path().join("other.url");
        std::fs::write(&path, "[InternetShortcut]\r\nURL=https://example.com").unwrap();
        std::fs::copy(&path, &other).unwrap();
        let single = shell_files(&[&path]);
        let multiple = shell_files(&[&path, &other]);
        let saved = Rc::new(Cell::new(0));
        let accept_save = Rc::new(Cell::new(false));
        let target: IDropTarget = ProductDropTarget {
            source: RefCell::new(None),
            reject_source: RefCell::new(Box::new(|| {})),
            callback: RefCell::new(Box::new({
                let saved = saved.clone();
                let accept_save = accept_save.clone();
                move |files: &[String], point, commit| {
                    // 单目标消费者（Dock 语义）自己拒绝整批；不在回调里 panic。
                    if files.len() != 1 {
                        return false;
                    }
                    assert_eq!(Path::new(&files[0]), path);
                    if point.x != 20 {
                        return false;
                    }
                    if commit {
                        if !accept_save.get() {
                            return false;
                        }
                        saved.set(saved.get() + 1);
                    }
                    true
                }
            })),
        }
        .into();
        let slot = POINTL { x: 20, y: 30 };
        let gap = POINTL { x: 10, y: 30 };
        let keys = MODIFIERKEYS_FLAGS::default();
        unsafe {
            let mut effect = DROPEFFECT_COPY;
            target
                .DragEnter(&multiple, keys, slot, &mut effect)
                .unwrap();
            assert_eq!(effect, DROPEFFECT_NONE);
            effect = DROPEFFECT_COPY;
            target.DragEnter(&single, keys, gap, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_NONE);
            effect = DROPEFFECT_COPY;
            target.DragOver(keys, slot, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            effect = DROPEFFECT_MOVE;
            target.Drop(&single, keys, slot, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_NONE);
            effect = DROPEFFECT_COPY;
            target.Drop(&single, keys, slot, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_NONE);
            assert_eq!(saved.get(), 0);
            accept_save.set(true);
            effect = DROPEFFECT_COPY;
            target.Drop(&single, keys, slot, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            assert_eq!(saved.get(), 1);
        }
        drop((target, single, multiple));
        unsafe { OleUninitialize() };
    }

    /// Dock 的单目标包装：多文件批仍然只接受一个，不改变既有契约。
    #[test]
    fn single_target_wrapper_rejects_a_batch() {
        let accepted = |_path: &str, _: POINTL, _: bool| true;
        let mut dock = super::single_only(accepted);
        assert!(dock(&["a".to_string()], POINTL { x: 0, y: 0 }, true));
        assert!(!dock(&["a".to_string(), "b".to_string()], POINTL { x: 0, y: 0 }, true));
    }

    /// 批路径按 Shell 顺序完整交付；设置窗口据此逐个绑定/入组。
    #[test]
    fn batch_paths_are_delivered_in_shell_order() {
        unsafe { OleInitialize(None) }.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.url");
        let second = dir.path().join("second.lnk");
        std::fs::write(&first, "x").unwrap();
        std::fs::write(&second, "x").unwrap();
        let data = shell_files(&[&first, &second]);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let seen_in = seen.clone();
        let target: IDropTarget = ProductDropTarget {
            source: RefCell::new(None),
            reject_source: RefCell::new(Box::new(|| {})),
            callback: RefCell::new(Box::new(move |files: &[String], _, commit| {
                if commit {
                    *seen_in.borrow_mut() = files.to_vec();
                }
                files.len() == 2
            })),
        }
        .into();
        let keys = MODIFIERKEYS_FLAGS::default();
        let point = POINTL { x: 12, y: 24 };
        unsafe {
            let mut effect = DROPEFFECT_COPY;
            target.DragEnter(&data, keys, point, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            effect = DROPEFFECT_COPY;
            target.Drop(&data, keys, point, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
        }
        let seen = seen.borrow().clone();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].ends_with("first.url"));
        assert!(seen[1].ends_with("second.lnk"));
        drop((target, data));
        unsafe { OleUninitialize() };
    }
}
