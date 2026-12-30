# Рекомендация памяти до установки

30 декабря 2026 года. Строки U07 и J03. Проверка выполнена на рабочей копии поверх `c8e70fe`, Rust 1.99.1 x86_64-pc-windows-msvc. Эталонные манифесты и происхождение DLL 1.0.558.0 описаны в [PACK-CHECKS.md](PACK-CHECKS.md).

## При выборе сборки

В выпуске 558 [RefreshPackMemoryCoreAsync](../../MainWindow.xaml.cs) обращался к [WeighFromSourceAsync](../../Packs/Installation/PortablePackSyncService.cs), если взвесить папку не удавалось. В первоначальной интеграции Rust всем ещё не установленным сборкам предлагалась одна оценка для данного компьютера.

Теперь [select_current](../../../Rust/crates/launcher/src/app/library.rs) различает установленную сборку и строку со звёздочкой. Для установленной сборки сохраняется подсчёт по файлам, включая вложенные JAR. Обновление пресета разрешено только при наличии `portable-pack.json`. Если после прерванной загрузки осталась лишь служебная папка, считать её за установленный клиент с нулём модов нельзя.

Для карточки со звёздочкой [preview_memory](../../../Rust/crates/packs/src/catalog/memory.rs) использует проверенный манифест предварительного просмотра того же источника. В расчёт входят версия игры, суммарный размер JAR под `mods`, содержимое `resourcepacks` и `shaderpacks`. Число модов равно большему из `modCount` и фактического числа перечисленных JAR. Отсутствие JAR, недоступный источник без пригодного кеша или ошибка проверки оставляют оценку по компьютеру и накопленным замерам. Для установки по кнопке «Играть» сохраняется отдельный свежий запрос.

Если опубликован `launcher/local-ai.json`, допускаются только наборы из `launcher/`. Общий предел для загружаемых архивов и отдельно для распакованных метаданных составляет 8 МиБ. [Plan::read](../../../Rust/crates/packs/src/ai.rs) проверяет рецепт, описание модели и привязку к SHA-256 мода. Расчёт запрашивает только метаданные. Установка модели, JAR, Java и запуск игрового процесса не вызываются. Временный каталог внутри `Minecraft/Personal/Temp` удаляется при выходе из операции.

[Profile](../../../Rust/crates/launcher/src/memory.rs) учитывает резерв ИИ, память видеокарты и подходящие замеры прошлых сессий. Результат публикуется только для того же поколения выбора. Рекомендация сама не меняет сохранённый размер кучи. Для ещё не установленной игры подсказка скина получает версию из того же расчёта.

## Проверка

| Проверка | Результат |
|---|---|
| 25 сохранённых манифестов, сравнение с `PackMemoryProfile.FromPublishedFiles` опубликованной DLL 558 | 25/25. Совпали версия, число модов, размеры модов и ресурсов. SHA-256 строк с резервом ИИ `164ff92698b0f0e13efbb7753c242a90e0156bac82f6d3f8a6522a74bd906937` |
| `MemorySizingService.GetRecommendedMemoryGb`, 8, 16 и 32 ГиБ для каждого профиля | 75/75. Видеопамять и прежние замеры в этом сравнении не задавались. Например, 644 мода дали 2, 6 и 8 ГиБ, 559 модов с ИИ дали 2, 3 и 7 ГиБ |
| Дополнительные запросы после получения манифеста | Для 24 обычных сборок ноль. Для сборки с ИИ один ZIP 13 450 байт с SHA-256 `6af6c0ddd06ee5d0f4053a5ceb3c4f04aa3f3fee6341c1a01ae0e2f998864c6e`. В Rust резерв 3072 МиБ прочитан из проверенных данных. В метод расчёта 558 резерв из того же дескриптора передан явно |
| Защита при ошибках | Отклонены несовпадение SHA мода, смешанный архив, превышение обоих лимитов. Прервана отменённая операция. Установочных папок и данных модели в стенде не осталось |
| Тесты с фильтром `memory::`, Clippy для двух пакетов с `--all-targets --no-deps -- -D warnings` | 7/7 в lanminecraft, 4/4 в lm-packs. Clippy прошёл |

Дополнительные запросы проверялись воспроизведением локальных ответов через тестовый транспорт. Эти проверки охватывают разбор манифеста, выбор допустимых данных и расчёт. Они не измеряют время появления рекомендации в работающем окне или фактический расход памяти JVM.

## Повторение

Использовать комплект из [PACK-CHECKS.md](PACK-CHECKS.md) с тем же порядком карточек и опубликованную DLL 558 в отдельном сеансе PowerShell 7. Команды не запускают окно или игру. При новом каталоге сначала сверить позицию дескриптора ИИ, размер резерва и хеши эталонов.

```powershell
python tools/workspace_storage.py --check
$ErrorActionPreference = 'Stop'
$run = Join-Path $PWD 'artifacts/agent-runs/rust-migration'
$dir = Join-Path $run 'packs'
$dll = (Get-ChildItem -LiteralPath "$run/reference" -File -Recurse -Filter LANMinecraft.dll |
    Select-Object -First 1).FullName
if ((Get-FileHash -LiteralPath $dll).Hash -ne '12c95a99774a32b86b987eb42ddb6ca5a425f3d472e1857c46be10288c8d8c15') {
    throw 'Ожидается DLL 558'
}
$null = [Reflection.Assembly]::LoadFrom($dll)
$rows = for ($i = 0; $i -lt 25; $i++) {
    $m = Get-Content -Raw -LiteralPath "$dir/$i.json" | ConvertFrom-Json
    $files = [Collections.Generic.List[ValueTuple[string,long]]]::new()
    foreach ($f in $m.files) {
        $files.Add([ValueTuple[string,long]]::new($f.path,$f.sizeBytes))
    }
    $p = [Minecraft.PackMemoryProfile]::FromPublishedFiles($files,$m.minecraftVersion,$m.modCount)
    if ($i -eq 2) {
        $p = [Minecraft.PackMemoryProfile]::new($p.ModCount,$p.ModBytes,$p.AssetBytes,$p.MinecraftVersion,$p.JarCount,3072)
    }
    $answers = foreach ($ram in @(8,16,32)) {
        [Minecraft.MemorySizingService]::GetRecommendedMemoryGb($p,[uint64]($ram * 1GB))
    }
    "$i|$($p.MinecraftVersion)|$($p.ModCount)|$($p.ModBytes)|$($p.AssetBytes)|$($p.LocalAiReserveMb)|$($answers -join ',')"
}
$weights = $rows | ForEach-Object { $_ -replace '\|[^|]+$','' }
$bytes = [Text.Encoding]::UTF8.GetBytes(($weights -join "`n"))
$env:CARGO_TARGET_DIR = Join-Path $run 'target'
$env:LM_PACK_QA_ROOT = $dir
$env:LM_MEMORY_ROWS = $rows -join "`n"
$env:LM_MEMORY_DIGEST = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLower()
cargo +1.99.1-x86_64-pc-windows-msvc test --manifest-path Rust/Cargo.toml --locked -p lm-packs -p lanminecraft -- memory:: --nocapture
cargo +1.99.1-x86_64-pc-windows-msvc clippy --manifest-path Rust/Cargo.toml --locked -p lm-packs -p lanminecraft --all-targets --no-deps -- -D warnings
```
