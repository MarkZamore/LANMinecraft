use super::*;

#[test]
fn real_hidden_hwnds_ready_once_modal_escape_and_toast_stack() -> WinResult<()> {
    let (updates, rx) = channel();
    let (tx, actions) = channel();
    let host = RefCell::new(Host {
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
        let _ = send(parent, WM_PAINT, 0);
        assert!(matches!(actions.try_recv(), Ok(Action::Ready)));
        SetWindowPos(
            parent,
            None,
            0,
            0,
            1200,
            840,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER,
        )?;
        let _ = send(parent, WM_PAINT, 0);
        assert!(host.borrow().error.is_none());
        assert!(actions.try_recv().is_err());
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
