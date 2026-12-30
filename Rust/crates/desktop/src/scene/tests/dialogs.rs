use super::*;

fn sample(title: &str, detail: &str, buttons: &[&str]) -> Message {
    Message {
        sequence: 1,
        title: title.into(),
        detail: detail.into(),
        buttons: buttons.iter().map(|s| (*s).to_owned()).collect(),
        ..Default::default()
    }
}
fn cases() -> [(&'static str, Message); 8] {
    [
        (
            "notice",
            sample(
                "Не удалось проверить обновления",
                "Проверьте подключение к интернету.",
                &[],
            ),
        ),
        (
            "preset",
            sample(
                "Заменить настройки управления пресетом сборки?",
                "",
                &["Заменить", "Оставить как есть"],
            ),
        ),
        (
            "build",
            sample(
                "Что сделать со сборкой All The Mods 10?",
                "",
                &[
                    "Убрать из списка",
                    "Удалить сборку",
                    "Удалить сборку с мирами",
                    "Удалить все сборки",
                    "Удалить все сборки с мирами",
                ],
            ),
        ),
        (
            "personal",
            sample(
                "Что сделать со сборкой Личная сборка?",
                "",
                &[
                    "Удалить сборку",
                    "Удалить сборку с мирами",
                    "Удалить все сборки с мирами",
                ],
            ),
        ),
        (
            "world",
            sample(
                "Вы точно хотите удалить мир «Мой мир»?",
                "",
                &["Удалить мир", "Удалить все миры"],
            ),
        ),
        (
            "batch",
            sample(
                "Удалить сборки (4) и их миры (7)?",
                "",
                &["Удалить", "Отмена"],
            ),
        ),
        (
            "receive-pack",
            sample(
                "Принять сборку от друга?",
                "Игрок предлагает сборку «Личная сборка» (7 МиБ).",
                &["Принять", "Отказаться"],
            ),
        ),
        (
            "receive-world",
            sample(
                "Принять мир от друга?",
                "Игрок передаёт вам мир «Мой мир», примерно 7 МиБ.",
                &["Принять", "Отказаться"],
            ),
        ),
    ]
}

#[test]
#[ignore = "Requires a managed UI run. See tools/RustUiBaseline."]
fn capture_dialogs() {
    let output = qa_dir("native-dialogs");
    let bg = PathBuf::from(std::env::var_os("LANMINECRAFT_UI_BACKGROUND").unwrap());
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    for scale in [1f32, 1.25, 1.5, 2.] {
        let width = 568.;
        let pw = (width * scale).ceil() as u32;
        let (measure, _) = Canvas::offscreen(pw, 1, scale, std::path::Path::new("")).unwrap();
        for (id, message) in cases() {
            let mut ui = Ui::new(
                Model {
                    message: Some(message),
                    ..Default::default()
                },
                channel().0,
            );
            let height = ui.dialog_height(&measure, width);
            let ph = (height * scale).ceil() as u32;
            let (canvas, bitmap) = Canvas::offscreen(pw, ph, scale, &bg).unwrap();
            ui.draw_secondary(&canvas, width, height);
            canvas.end().unwrap();
            dump_png(&bitmap, pw, ph, &output, &format!("{id}-{scale}x"));
        }
    }
    unsafe {
        CoUninitialize();
    }
}
