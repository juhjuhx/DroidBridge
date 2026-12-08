use super::{BridgeError, ShareOutcome};
use ::windows::core::{factory, w, AgileReference, Error, IInspectable, Interface, HSTRING};
use ::windows::ApplicationModel::DataTransfer::{
    DataPackage, DataRequestedEventArgs, DataTransferManager, ShareCompletedEventArgs,
};
use ::windows::Foundation::TypedEventHandler;
use ::windows::Storage::{IStorageItem, StorageFile};
use ::windows::Win32::Foundation::{E_NOINTERFACE, HWND, WAIT_FAILED};
use ::windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_SINGLETHREADED};
use ::windows::Win32::UI::{Shell::IDataTransferManagerInterop, WindowsAndMessaging::*};
use std::future::{Future, IntoFuture};
use std::path::PathBuf;
use std::pin::pin;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};
use windows_collections::IIterable;

pub async fn share(
    files: Vec<PathBuf>,
    shutdown: impl Future<Output = ()>,
) -> Result<ShareOutcome, BridgeError> {
    let stopping = Arc::new(AtomicBool::new(false));
    let signal = stopping.clone();
    // HWNDs, apartment-bound COM instances, and their teardown stay on one thread.
    let (completed, mut worker) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("dropbridge-share-sta".into())
        .spawn(move || {
            let _ = completed.send(share_on_sta(files, &signal));
        })?;
    let result = tokio::select! {
        biased;
        result = &mut worker => result,
        _ = shutdown => {
            stopping.store(true, Ordering::Release);
            worker.await
        }
    };
    result.map_err(|error| BridgeError::Protocol(format!("Windows 分享工作：{error}")))?
}

fn share_on_sta(files: Vec<PathBuf>, stopping: &AtomicBool) -> Result<ShareOutcome, BridgeError> {
    if stopping.load(Ordering::Acquire) {
        return Ok(ShareOutcome::Cancelled);
    }
    let _apartment = Apartment::initialize()?;
    if !DataTransferManager::IsSupported().map_err(win_error)? {
        return Err(BridgeError::NoRoute);
    }

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut items = Vec::with_capacity(files.len());
    for path in files {
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))
            .map_err(win_error)?;
        let mut pending = pin!(file.clone().into_future());
        loop {
            if let Poll::Ready(result) = pending
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
            {
                let item = result
                    .map_err(win_error)?
                    .cast::<IStorageItem>()
                    .map_err(win_error)?;
                items.push(Some(item));
                break;
            }
            if stopping.load(Ordering::Acquire) || Instant::now() >= deadline {
                if let Err(error) = file.Cancel() {
                    tracing::warn!(
                        hresult = error.code().0,
                        "Windows StorageFile cancellation failed"
                    );
                }
                return if stopping.load(Ordering::Acquire) {
                    Ok(ShareOutcome::Cancelled)
                } else {
                    Err(BridgeError::Protocol("Windows 分享準備逾時".into()))
                };
            }
            pump_messages().map_err(win_error)?;
        }
    }
    if stopping.load(Ordering::Acquire) {
        return Ok(ShareOutcome::Cancelled);
    }

    let window = ShareWindow::new().map_err(win_error)?;
    let interop =
        factory::<DataTransferManager, IDataTransferManagerInterop>().map_err(win_error)?;
    let manager: DataTransferManager =
        unsafe { interop.GetForWindow(window.0) }.map_err(win_error)?;
    let data = DataPackage::new().map_err(win_error)?;
    data.Properties()
        .and_then(|props| props.SetTitle(&HSTRING::from("DropBridge")))
        .map_err(win_error)?;
    let items: IIterable<IStorageItem> = items.into();
    data.SetStorageItemsReadOnly(&items).map_err(win_error)?;
    let mut listeners = ShareListeners {
        manager,
        data,
        request: None,
        completed: None,
        cancelled: None,
    };
    let (publish, terminal) = mpsc::sync_channel(1);
    let on_complete = publish.clone();
    listeners.completed = Some(
        listeners
            .data
            .ShareCompleted(
                &TypedEventHandler::<DataPackage, ShareCompletedEventArgs>::new(move |_, _| {
                    let _ = on_complete.try_send(Ok(ShareOutcome::HandedOff));
                    Ok(())
                }),
            )
            .map_err(win_error)?,
    );
    let on_cancel = publish.clone();
    listeners.cancelled = Some(
        listeners
            .data
            .ShareCanceled(&TypedEventHandler::<DataPackage, IInspectable>::new(
                move |_, _| {
                    let _ = on_cancel.try_send(Ok(ShareOutcome::Cancelled));
                    Ok(())
                },
            ))
            .map_err(|error| match error.code() {
                E_NOINTERFACE => BridgeError::Protocol(
                    "系統分享需要 Windows 10 版本 2004（組建 19041）或更新版本的取消事件。".into(),
                ),
                _ => win_error(error),
            })?,
    );

    let package = AgileReference::new(&listeners.data).map_err(win_error)?;
    listeners.request = Some(
        listeners
            .manager
            .DataRequested(&TypedEventHandler::<
                DataTransferManager,
                DataRequestedEventArgs,
            >::new(move |_, args| {
                let result = args
                    .ok()
                    .and_then(|args| args.Request())
                    .and_then(|request| request.SetData(&package.resolve()?));
                if let Err(error) = &result {
                    let _ = publish.try_send(Err(win_error(error.clone())));
                }
                result
            }))
            .map_err(win_error)?,
    );

    if stopping.load(Ordering::Acquire) {
        return Ok(ShareOutcome::Cancelled);
    }
    unsafe {
        let _ = ShowWindow(window.0, SW_SHOWNORMAL);
        interop.ShowShareUIForWindow(window.0).map_err(win_error)?;
    }
    let deadline = Instant::now() + Duration::from_secs(5 * 60);
    loop {
        if let Ok(result) = terminal.try_recv() {
            return result;
        }
        if stopping.load(Ordering::Acquire) || !window.is_open() {
            return Ok(ShareOutcome::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(BridgeError::Protocol(
                "未取得 Windows 系統分享結果，作業已逾時".into(),
            ));
        }
        pump_messages().map_err(win_error)?;
    }
}

fn win_error(error: Error) -> BridgeError {
    BridgeError::Protocol(format!(
        "Windows 系統分享失敗（HRESULT 0x{:08X}）",
        error.code().0 as u32
    ))
}

fn pump_messages() -> ::windows::core::Result<()> {
    unsafe {
        if MsgWaitForMultipleObjectsEx(None, 40, QS_ALLINPUT, MWMO_INPUTAVAILABLE) == WAIT_FAILED {
            return Err(Error::from_thread());
        }
        let mut msg = MSG::default();
        for _ in 0..64 {
            if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

struct Apartment;
impl Apartment {
    fn initialize() -> Result<Self, BridgeError> {
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.map_err(win_error)?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

struct ShareWindow(HWND);
impl ShareWindow {
    fn new() -> ::windows::core::Result<Self> {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("DropBridge 系統分享"),
                WS_CAPTION | WS_SYSMENU,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                440,
                120,
                None,
                None,
                None,
                None,
            )
        }
        .map(Self)
    }

    fn is_open(&self) -> bool {
        unsafe { IsWindow(Some(self.0)).as_bool() }
    }
}
impl Drop for ShareWindow {
    fn drop(&mut self) {
        if self.is_open() {
            if let Err(error) = unsafe { DestroyWindow(self.0) } {
                tracing::warn!(
                    hresult = error.code().0,
                    "Windows share owner could not be closed"
                );
            }
        }
    }
}

struct ShareListeners {
    manager: DataTransferManager,
    data: DataPackage,
    request: Option<i64>,
    completed: Option<i64>,
    cancelled: Option<i64>,
}
impl Drop for ShareListeners {
    fn drop(&mut self) {
        let results = [
            self.request.map(|id| self.manager.RemoveDataRequested(id)),
            self.completed.map(|id| self.data.RemoveShareCompleted(id)),
            self.cancelled.map(|id| self.data.RemoveShareCanceled(id)),
        ];
        for error in results.into_iter().flatten().filter_map(Result::err) {
            tracing::warn!(
                hresult = error.code().0,
                "Windows share listener could not be removed"
            );
        }
    }
}
