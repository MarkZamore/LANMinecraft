# Эталон интерфейса LANMinecraft 558

Инструменты разработчика под Windows x64. Программа на Rust их не запускает. Исходный коммит 558 — `372cbd9d089d06115a3a694cadefa9b008fc080b`. В `reference-558.json` сохранены SHA-256 132 PNG, геометрия видимых элементов относительно RootGrid в DIP, прокрутка, версия ОС и хеши исходных ресурсов. Большие снимки восстанавливаются из того же исходного кода.

| Профиль | Состояния для каждого размера и DPI | PNG |
|---|---|---:|
| base | Закрытые секции, раскрытые секции в начале и конце прокрутки, библиотека, карточка и моды | 72 |
| grouped | Шесть карточек, счётчики времени, четыре группы модов и раскрытый аддон | 36 |
| modules | Вспомогательные библиотеки в конце страницы, свёрнутые и раскрытые | 24 |

Клиентские размеры 804×521, 820×549, 1424×861 DIP. Масштаб 100%, 125%, 150%, 200%. WPF рисует через штатный `MeasureLayout` с настоящими контролами, программным рендерингом и отключёнными обработчиками запуска. Снимок экрана рабочего стола не используется. Нативная тестовая модель повторяет исходные состояния XAML до обработки Loaded, в том числе «Сохранить никнейм» при заполненном имени, приглушённую рекомендацию памяти и активные кнопки отправки. В запущенном приложении эти состояния вычисляются по текущим данным.

## Подготовка

Нужны PowerShell 7, Python 3.11+ с Pillow, .NET SDK 10 для измерений 558 и штатный Rust toolchain проекта. Живое сравнение требует также pywin32. Подготовьте каталог задачи с `RUN.json` по [AGENTS.md](../../AGENTS.md). Команды выполняются в корне репозитория. Изолированные установки для живой проверки в каталог эталона не копировать.

```powershell
python tools/workspace_storage.py --check
$run = (Resolve-Path -LiteralPath 'artifacts/agent-runs/rust-migration').Path
$ui = Join-Path $run 'ui'
$env:CARGO_TARGET_DIR = Join-Path $run 'target'
& ./tools/Prepare-DesktopComponentTests.ps1
$fixture = $env:LANMINECRAFT_DESKTOP_TEST_COMPONENTS
$assets = (Get-Content -Raw (Join-Path $fixture 'locations.json') | ConvertFrom-Json).assets
$env:LANMINECRAFT_UI_BACKGROUND = (Resolve-Path (Join-Path (Split-Path $fixture -Parent) "$assets/assets/Background.png")).Path
$rev = '372cbd9d089d06115a3a694cadefa9b008fc080b'
dotnet build Program/Minecraft.csproj -c Release -p:SkipPortableIdentityAdapter=true -p:ReleaseNumber=558 -p:SourceRevisionId=$rev
dotnet build tools/MeasureLayout -c Release -p:BuildProjectReferences=false -p:SkipPortableIdentityAdapter=true -p:ReleaseNumber=558
python -B tools/RustUiBaseline/baseline.py capture "$ui/baseline" --extra grouped modules
python -B tools/RustUiBaseline/baseline.py check "$ui/baseline" --frozen
```

`capture` откажется записывать в существующий каталог. При незавершённом запуске `--resume` проверяет уже готовые профили и запускает недостающие. `check` сверяет исходные манифесты, размеры, состав PNG, хеши, геометрию и неподвижность верхних кнопок. Ключ `--frozen` дополнительно проверяет сохранённый в Git эталон. Отличия версии Windows или рендеринга шрифтов нужно разбирать отдельно.

## Сравнение отрисовки

```powershell
python tools/workspace_storage.py --check
$env:LANMINECRAFT_UI_RUN = $ui
$output = Join-Path $ui 'dialog-build'
dotnet build tools/RustUiBaseline/Dialogs -c Release --artifacts-path $output
$tool = Get-ChildItem -LiteralPath "$output/bin" -Recurse -File -Filter Dialogs.dll | Select-Object -First 1
dotnet $tool.FullName $PWD --order | Set-Content -LiteralPath "$ui/order.json" -Encoding utf8NoBOM
Push-Location Rust
try {
    cargo test --locked -p lm-desktop
    cargo test --locked -p lm-desktop capture_native -- --ignored --nocapture
} finally { Pop-Location }
python -B tools/RustUiBaseline/baseline.py compare "$ui/baseline" "$ui/native" "$ui/diff.json" --frozen --pixels-only
```

Тест `capture_native` вызывает тот же Rust-код отрисовки, что окно, с Direct2D и DirectWrite на WIC. Подготовленные данные набираются из `Program/LibrarySeed` и `Program/Changelog.md`. PNG WPF в нативный рендерер не поступают. При наличии `order.json` проверяются индексы всех строк из пяти архивов после сортировки по имени. Эталон вычисляет .NET 10 через `CurrentCultureIgnoreCase`, Rust применяет `lm_packs::compare` на том же компьютере. За один прогон формируется один новый каталог `native`. Для быстрого замера 11 состояний при минимальном размере и 100% предусмотрена переменная `LANMINECRAFT_UI_PROBE=1`, перед полным запуском её нужно снять.

Сравнение возвращает 1 при любом отличии RGBA или отсутствии кадра. В отчёте по каждому отличающемуся кадру даны границы в пикселях, число изменённых пикселей, максимум и среднее по пикселям наибольшего абсолютного отклонения канала в диапазоне 0–255. Никакой автоматической терпимости нет. `--profile base` ограничивает набор. Для проверки геометрии снимите `--pixels-only` и предоставьте `native/geometry.json` с ключами имён кадров и значениями `geometry` или `bodyOffset` в формате эталона. Текущий Rust-экспортёр формирует только растры, отсутствие геометрии считается ошибкой в полном режиме.

## Диалоги

Дополнительный стенд компилируется только для вызова конструкторов 558 из `LANMinecraft.dll` в папке MeasureLayout. Его нельзя включать в Rust EXE. Тесты создают одинаковые вымышленные данные для восьми случаев. Это уведомление, пресет, удаление сборки, личной сборки и мира, подтверждение массового удаления и два предложения приёма. Сохраняются клиентские области без системного заголовка. Ширина 568 DIP включает два поля по 24 DIP. Высоту каждый рендерер вычисляет независимо.

```powershell
python tools/workspace_storage.py --check
$output = Join-Path $ui 'dialog-build'
dotnet build tools/RustUiBaseline/Dialogs -c Release --artifacts-path $output
$tool = Get-ChildItem -LiteralPath "$output/bin" -Recurse -File -Filter Dialogs.dll | Select-Object -First 1
dotnet $tool.FullName $PWD "$ui/wpf-dialogs"
Push-Location Rust
try {
    cargo test --locked -p lm-desktop capture_dialogs -- --ignored --nocapture
} finally { Pop-Location }
python -B tools/RustUiBaseline/baseline.py dialogs "$ui/wpf-dialogs" "$ui/native-dialogs" "$ui/dialog-diff.json"
```

## Живые окна

Два отдельных проверочных экземпляра с уже подготовленными данными и отключённой установкой обновлений должны находиться внутри `artifacts/agent-runs/<task-id>`. Остановите другие проверки этих экземпляров. В примере используются выделенные для миграции пути.

```powershell
python -B tools/RustUiBaseline/live.py "$run/reference" "$run/Лаунчер Rust" "$ui/live.json"
```

Сценарий последовательно запускает оба EXE, ждёт 7 секунд после обнаружения главного окна, вызывает `PrintWindow` только для клиентской области HWND своего PID и закрывает приложение. При ошибке захвата проверка прерывается. Растры и пользовательские строки на диск не выводятся. Измеряются размеры, DPI, хеши EXE и отклонения RGB для совпавших размеров. Значения `bestShift` нужны для диагностики смещения отдельных групп элементов и не применяются к итоговому сравнению. Содержимое зависит от каталога, состояния Steam и сети. Запуск не проверяет Snap, перенос окна между экранами или работу игры.

После сравнения удаляйте только свои восстановимые кадры и результаты сборки по правилам проекта. Сохраняйте снимки незавершённой сверки до даты из `RUN.json`.

## Состояние сверки за 30 декабря 2026

Все размеры растров совпали. Строгое сравнение не прошло. Значения Δ ниже усредняют по кадрам среднее максимальное отклонение канала. Диапазон канала 0–255. Изменённым считается пиксель, в котором хотя бы один канал отличается хотя бы на один уровень.

| Сценарий | Проверены | Отличаются | Пиксели с изменениями | Δ |
|---|---:|---:|---:|---:|
| [Основные состояния WPF и D2D](comparison.json) | 132 | 132 | 47 524 804 из 203 153 049 | 2,0475 |
| [Диалоги WPF и D2D](dialog-comparison.json) | 32 | 32 | 876 737 из 5 966 556 | 1,2444 |
| [Два запущенных EXE на 200%](live-compact.json) | 1 | 1 | 303 907 из 1 693 086 | 3,5367 |

Живой замер относится к сборке `cc56cd87…`, сделанной до последних исправлений обводки и скруглений. Сопоставлены клиентские области 1614×1049 при общем размере окна 1640×1120. Эти установки имеют разный каталог и статус проверки обновлений. У тестовой Rust-сборки автоматическая установка обновления отключена. Для новых EXE нужно повторять отдельный замер.

В [эталоне диалогов](dialogs-558.json) сохранены геометрия и SHA-256. В кадрах встречаются сдвиги базовой линии шрифта и обводки на единицы физических пикселей. В больших деревьях модов заметнее расхождения колонок. Принимаемые пользователем пороги отличий не установлены. Проверка на нескольких физических мониторах и непрерывная сверка кадров переходов ещё требуются. [Разбор отклонений и функциональные проверки](../../Program/Docs/RustMigration/UI-CHECKS.md).
