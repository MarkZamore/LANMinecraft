use super::*;

#[test]
fn private_roboto_weights_and_repair_caption_fit_the_minimum_play_button() -> Result<()> {
    let fonts = Fonts::new()?;
    // SAFETY: the private collection owns both font files for the whole test.
    // DirectWrite fills only the outputs supplied by this thread.
    unsafe {
        let mut family = 0;
        let mut found = windows_core::BOOL::default();
        fonts
            .collection
            .FindFamilyName(w!("Roboto"), &mut family, &mut found)?;
        assert!(found.as_bool());
        for (role, weight) in [
            (Font::Body, 400),
            (Font::Caption, 400),
            (Font::Paragraph, 400),
            (Font::Heading, 600),
            (Font::Button, 600),
            (Font::Tag, 600),
        ] {
            let layout = fonts.layout("Сборка", role, Align::Left, 400., 44.)?;
            let mut actual = DWRITE_FONT_WEIGHT::default();
            layout.GetFontWeight(0, &mut actual, None)?;
            assert_eq!(actual.0, weight);
        }
        for scale in [1f32, 1.25, 1.5, 2.] {
            let main = ((804. - 72.) * 2. / 3. * scale).round() / scale;
            let button = ((main - 8.) * 0.6 * scale).round() / scale;
            for caption in [
                "Восстановление сборки",
                "Восстановление сборки: 1024 / 1024 МБ (123 МБ/с)",
            ] {
                let layout = fonts.layout(
                    caption,
                    Font::Heading,
                    Align::WrapCenter,
                    button - 6.,
                    1024.,
                )?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut metrics)?;
                assert!(
                    metrics.width > 0. && metrics.width <= button - 6. && metrics.height <= 44.,
                    "{scale}×: {caption} {} × {}",
                    metrics.width,
                    metrics.height
                );
            }
        }
    }
    Ok(())
}
