use super::*;
use crate::{Card, Requirements};
use std::{
    sync::mpsc::channel,
    thread,
    time::{Duration, Instant},
};

fn query_library(hwnd: HWND) -> WinResult<()> {
    unsafe {
        let client: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        let root = client.ElementFromHandle(hwnd)?;
        let find = |title: &str| {
            root.FindFirst(
                TreeScope_Children,
                &client.CreatePropertyCondition(UIA_NamePropertyId, &title.into())?,
            )
        };
        let heading = find("Экспедиции")?;
        assert_eq!(heading.CurrentControlType()?, UIA_TextControlTypeId);
        let level = heading.GetCurrentPropertyValue(UIA_HeadingLevelPropertyId)?;
        assert_eq!(i32::try_from(&level)?, HeadingLevel2.0);
        let first = find("Пробная сборка")?;
        assert_eq!(first.CurrentHelpText()?.to_string(), "Низкие требования");
        assert_eq!(first.CurrentControlType()?, UIA_ButtonControlTypeId);
        let area = first.CurrentBoundingRectangle()?;
        assert!(area.right > area.left && area.bottom > area.top);
        let last = find("Последняя сборка")?;
        assert!(last.CurrentIsOffscreen()?.as_bool());
        let action: IUIAutomationInvokePattern =
            last.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        action.Invoke()
    }
}

fn library(hwnd: HWND, host: &RefCell<Host>) -> WinResult<()> {
    let paint = || unsafe {
        SendMessageW(hwnd, WM_PAINT, None, None);
    };
    paint();
    let button = host
        .borrow()
        .ui
        .accessible_items()
        .into_iter()
        .find(|i| i.name == "Библиотека")
        .unwrap();
    host.borrow_mut().ui.accessible_action(&button, true);
    paint();
    let handle = hwnd.0 as usize;
    let worker = thread::spawn(move || unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let result = query_library(HWND(handle as _));
        CoUninitialize();
        result
    });
    let limit = Instant::now() + Duration::from_secs(10);
    loop {
        let done = worker.is_finished();
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        if done {
            break;
        }
        assert!(Instant::now() < limit, "UIA response timeout");
        thread::sleep(Duration::from_millis(2));
    }
    worker.join().unwrap()?;
    assert!(host.borrow().accessibility.is_some(), "WM_GETOBJECT");
    paint();
    assert!(
        host.borrow()
            .ui
            .accessible_items()
            .iter()
            .any(|item| item.name.contains("Описание последней сборки"))
    );
    Ok(())
}

#[test]
fn real_uia_client_reads_library_h2_help_offscreen_and_invokes_card() -> WinResult<()> {
    let mut cards: Vec<_> = (0..24)
        .map(|i| Card {
            id: i.to_string(),
            group: "Экспедиции".into(),
            name: format!("Сборка {i}"),
            ..Default::default()
        })
        .collect();
    cards[0].name = "Пробная сборка".into();
    cards[0].requirements = Requirements::Low;
    cards[23].name = "Последняя сборка".into();
    cards[23].description = "Описание последней сборки".into();
    let host = RefCell::new(Host {
        background: None,
        popup: None,
        accessibility: None,
        ui: Ui::new(
            Model {
                library: cards.into(),
                ..Default::default()
            },
            channel().0,
        ),
        rx: channel().1,
        canvas: None,
        error: None,
        surrogate: None,
        fast: false,
        ready: false,
        role: Role::Main,
        children: vec![],
    });
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class = w!("LANMinecraft.Test.Accessibility");
        let wnd = WNDCLASSW {
            lpfnWndProc: Some(dispatch),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        };
        assert_ne!(RegisterClassW(&wnd), 0);
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE,
            class,
            w!("LANMinecraft UIA"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            820,
            560,
            None,
            None,
            Some(instance),
            None,
        )?;
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            (&host as *const RefCell<Host>) as isize,
        );
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| library(hwnd, &host)));
        DestroyWindow(hwnd)?;
        UnregisterClassW(class, Some(instance))?;
        drop(host);
        CoUninitialize();
        result.unwrap()
    }
}
