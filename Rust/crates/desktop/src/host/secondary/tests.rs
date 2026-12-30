use super::*;
mod frame;

#[test]
fn real_hidden_hwnds_ready_once_modal_escape_and_toast_stack() -> WinResult<()> {
    let (updates, rx) = channel();
    let (tx, actions) = channel();
    let host = RefCell::new(Host {
        background: None,
        popup: None,
        accessibility: None,
        ui: Ui::new(Model::default(), tx),
        rx,
        canvas: None,
        error: None,
        surrogate: None,
        fast: false,
        ready: false,
        role: Role::Main,
        children: vec![],
    });
    unsafe {
        let _dpi = frame::ThreadDpi::per_monitor();
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let test_class = w!("LANMinecraft.Test.HiddenHost");
        register(instance, test_class)?;
        let parent = CreateWindowExW(
            WS_EX_NOACTIVATE,
            test_class,
            w!(""),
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
            parent,
            GWLP_USERDATA,
            (&host as *const RefCell<Host>) as isize,
        );
        let send = |hwnd, msg, key| SendMessageW(hwnd, msg, Some(WPARAM(key)), Some(LPARAM(0)));
        theme(parent);
        for (attribute, expected) in [
            (DWMWA_USE_IMMERSIVE_DARK_MODE, 1),
            (DWMWA_SYSTEMBACKDROP_TYPE, 2),
        ] {
            let mut actual = 0_i32;
            match DwmGetWindowAttribute(parent, attribute, (&raw mut actual).cast(), 4) {
                Ok(()) => {
                    eprintln!("DWM attribute {} = {actual}", attribute.0);
                    assert_eq!(actual, expected);
                }
                Err(e) => eprintln!("DWM attribute {} unavailable: {e}", attribute.0),
            }
        }
        assert!(!IsWindowVisible(parent).as_bool());
        let _ = send(parent, WM_PAINT, 0);
        assert!(matches!(actions.try_recv(), Ok(Action::Ready)));
        frame::verify(parent, &host, &updates)?;
        let scale = GetDpiForWindow(parent) as f32 / 96.;
        SetWindowPos(
            parent,
            None,
            0,
            0,
            (1000. * scale) as i32,
            (680. * scale) as i32,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER,
        )?;
        let _ = send(parent, WM_PAINT, 0);
        assert!(host.borrow().error.is_none());
        assert!(actions.try_recv().is_err());
        host.borrow_mut().ui.update(Model {
            selected_pack: "22".into(),
            packs: (0..24)
                .map(|i| crate::Choice {
                    id: i.to_string(),
                    label: format!("Сборка {i}"),
                })
                .collect(),
            ..Default::default()
        });
        let _ = send(parent, WM_PAINT, 0);
        for _ in 0..14 {
            host.borrow_mut().ui.key(9, false, false, false);
            host.borrow_mut().ui.key(115, false, false, false);
            if host.borrow().ui.list_open() {
                break;
            }
        }
        assert!(host.borrow().ui.list_open());
        let _ = send(parent, WM_PAINT, 0);
        assert!(host.borrow().popup.is_some());
        frame::monitor_roundtrip(parent, &host)?;
        let list = host.borrow().popup.as_ref().unwrap().test_geometry().0;
        host.borrow_mut().ui.motion = true;
        let before = host.borrow().ui.list_motion();
        let _ = send(list, WM_MOUSEWHEEL, 120 << 16);
        assert_eq!(
            host.borrow().ui.list_motion(),
            (before.0 - 36., 0., before.2)
        );
        let _ = send(parent, WM_MOUSEWHEEL, (-120i16 as u16 as usize) << 16);
        assert_eq!(host.borrow().ui.list_motion(), before);
        let _ = send(list, WM_MOUSEWHEEL, (-120i16 as u16 as usize) << 16);
        assert!(host.borrow().ui.list_motion().1 < 0.);
        assert!(actions.try_recv().is_err());
        for key in [13, 27, 115] {
            let _ = send(parent, WM_KEYDOWN, key);
            assert!(!host.borrow().ui.list_open());
            assert!(host.borrow().popup.is_none());
            let _ = send(parent, WM_PAINT, 0);
            let _ = send(parent, WM_KEYDOWN, 115);
            let _ = send(parent, WM_PAINT, 0);
            assert!(host.borrow().popup.is_some());
        }
        let _ = send(parent, WM_KEYDOWN, 40);
        assert!(matches!(actions.try_recv(),Ok(Action::SelectPack(id)) if id=="23"));
        assert!(host.borrow().popup.is_none());
        for sequence in 1..=5 {
            let message = Message {
                sequence,
                toast: sequence > 1,
                title: "Заголовок".into(),
                detail: "Сообщение".into(),
                buttons: vec!["Принять".into(), "Отмена".into()],
                default_button: Some(1),
            };
            updates
                .send(Model {
                    message: Some(message),
                    ..Default::default()
                })
                .unwrap();
            let _ = send(parent, WM_TIMER, 1);
        }
        assert!(!IsWindowEnabled(parent).as_bool());
        let state = host.borrow();
        assert_eq!(state.children.len(), 4);
        for child in &state.children {
            assert!(!IsWindowVisible(child.handle).as_bool());
            let _ = send(child.handle, WM_PAINT, 0);
            assert!(child.host.borrow().error.is_none());
        }
        let dialog = state.children[0].handle;
        drop(state);
        let _ = send(dialog, WM_KEYDOWN, 27);
        assert!(matches!(
            actions.try_recv(),
            Ok(Action::Answer {
                sequence: 1,
                button: None
            })
        ));
        let _ = send(dialog, FINISH, 0);
        assert!(IsWindowEnabled(parent).as_bool());
        let _ = send(parent, WM_TIMER, 1);
        assert_eq!(host.borrow().children.len(), 3);
        host.borrow_mut().children.clear();
        SetWindowLongPtrW(parent, GWLP_USERDATA, 0);
        DestroyWindow(parent)?;
        UnregisterClassW(SECONDARY, Some(instance))?;
        UnregisterClassW(test_class, Some(instance))?;
        drop(host);
        CoUninitialize();
    }
    Ok(())
}
