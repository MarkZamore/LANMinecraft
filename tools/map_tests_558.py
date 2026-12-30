#!/usr/bin/env python3
"""Build the public 558 case inventory from three local VSTest reports.

No application or test binaries run here. All mutable output stays in memory
until the profiles, argument disclosure policy and source declarations match.
"""
import argparse
from collections import Counter, defaultdict
from hashlib import sha256
from io import BytesIO
import json
from pathlib import Path
import re
import subprocess
from uuid import UUID
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parents[1]
DOCS = ROOT / "Program/Docs/RustMigration"
OUTPUT = DOCS / "TEST-MAPPING.json"
ORIGIN = "372cbd9d089d06115a3a694cadefa9b008fc080b"
REFERENCE = "c8e70fedfe4b9c0a17e7f90201009525610535b7"
SOURCE = "https://github.com/MarkZamore/LANMinecraft/blob/"
# Digest of accepted test IDs, display names, methods and membership, BEFORE
# filtering. New or changed arguments must be reviewed before public export.
APPROVED = "0029655632abeea867184c00dd9f9e3636f98cf9f925d1045d25dd875d79d594"
RENAMED = {
    "TheOldestSupportedMinecraft_UsesTheLegacySkinCanvas": "TheOldestSupportedMinecraft_IsStill1_7"
}

# Manual routing to IMPLEMENTATION.md. Each scope is an area for review,
# never an assertion that any Rust test covers the referenced C# checks.
# Matrix IDs | observed responsibility | test classes (without Tests suffix)
SCOPES = """
B01 B02 B03 B04 B07 | Контейнер EXE, загрузка компонентов и защита кеша | DesktopBootstrapCache NativePortableHost
B07 B10 | Границы записи, реестр, окружение дочернего процесса | Portability PowerShellChildEnvironment GameProcessEnvironment PortableJavaEnvironment
B08 P06 S10 | Версии документов, протокол и удалённые возможности | MigrationLeftovers PortableFormat
V07 | Агент уведомлений, показ, DPI, исчезновение и фокус | NoticeOverlayAgent GameNoticeOverlayService PeerNoticeFade PeerNoticeOverlay PeerArrivalNotifier
R07 | Сборка, проверки, упаковка и порядок публикации | ReleaseWorkflow
W09 | Состав, сжатие, согласие и квитанция диагностического отчёта | BugReportAcknowledgement BugReportCompleteness BugReportGzip BugReportPanel BugReportService SupportDiagnosticSnapshot SupportReportModList SupportReportWorldList
J05 | Сверка PID и времени старта игрового процесса | ClientPresence
J06 | Обычное завершение и зависание после завершения игрового потока | ClientShutdownHang
J01 P08 | Итоговая команда Java, наследование и приоритет аргументов | FinalJvmArguments HeapTuningArgument InheritedGameArguments MinecraftLaunchPolicy PackJvmArguments
J02 | Длинная команда Java, версия JVM, кодировка и файл аргументов | JavaLaunchArgumentFile
J03 J04 J06 | Диагностика старта, нехватка памяти, рекомендации после сбоя | MinecraftLaunchFailure OutOfMemoryExit
V09 J05 | Позиция и видимость окна игры при запуске | MinecraftStartupWindow
I01 I02 U09 | Проверка перед игрой, единый план и ход загрузки | PackDownloadProgress PackPlayFreshManifest PackPreparationDownload
I06 B07 | Декларация контекста запуска и проверка локального адреса | PackLaunchContext
B13 B08 | Уборка устаревших файлов, занятость, отмена и возобновление | DeprecatedFileCleanupService LauncherMaintenancePass LauncherMaintenance StructureCleanupService
B08 B09 B13 | Старые имена каталогов, границы уборки и маркер схемы | LauncherStorageCleanup
B14 | Ротация и лимиты журналов | LogVolume
P02 V04 V05 | Дерево модов, счётчики, названия, ссылки и описание | CatalogModGroup CatalogPresentation PackCatalogOverview PublishedModCount
P04 P05 | Источники, идентификаторы и старые имена | CatalogSourceMarker TerraFirmaCatalogRename
P01 P04 | Приоритет сетевого индекса, кеша и встроенных данных | KnownPack PackCatalogAuthority PackCatalogFreshness PackCatalog
P03 V01 | Состав библиотеки, видимость и возможность выбора | LibraryAvailability LocalPackVisibility PackCatalogPlayMembership
P01 P02 V08 | Стартовое обновление и подготовка карточек | LibraryOverviewPreparation LibraryStartupRefresh PackCatalogStagedStartup
P02 P05 | Название карточки и согласованность источника | PackCatalogDisplayName PackDisplayName PackDisplayNamesResolver
P07 P08 | Определение версии и загрузчика, противоречивые метаданные | AutoRuntimeInference PackAutoManifestService PackDetection ModRuntimeMetadata StrictVersionRange VersionRange
P14 | Расчёт состава удаления и сохранение чужих данных | BuildRemovalService
P09 | Пресет управления, слияние, повтор и восстановление | ControlsPresetMergeTwice ControlsPresetRemoteSync ControlsPresetRepair ControlsPresetService ControlsPresetWatch
P10 P11 | Авторские и личные файлы, конфликты и миграция экземпляра | ManagedPackCleanup ModOwnedDirectory OptionsDefaults PackInstanceContentPolicy PackInstanceMigration PackOwnedFile JeiBookmarkPersistence
P13 | Однократный сброс по явному запросу сборки | MinimapReset PlayerModelReset
I02 P14 | Взаимное исключение подготовки, установки и удаления | PackAccess
P12 I03 | Архивы ресурсов, шейдеры и сохранение пользовательских ZIP | PackArchive PackInstanceArchive ResourcePackDefaults
I05 | Хеш совместимости и проверка кеша | PackHashService
P10 S12 | Подготовка транспортных модов в экземпляре | PackInstanceTransport
P08 I04 | Версии возможностей сборки и отказ неизвестного формата | PackLauncherFeatures
P05 | Переименование, перенос состояния и восстановление | PackRenameMigration TerraFirmaPackMigration
W08 | Архив, согласие, приём и отказ при передаче сборки | PackTransfer
I02 I03 I04 | Установка, проверка, ремонт, прерывание и откат | PackUpdateSameSize PortablePackSyncServiceE2E PortablePackSyncService
I09 I13 | Библиотеки, ресурсы, распаковка и нативные зависимости | DerivedAssetLayout ExtractionCache LegacyOpenAlBootstrap LoaderLibraryTracking
I11 I12 I13 | Профили Fabric, Legacy Fabric, Quilt и выбор игрового JAR | FabricProfileMirror KnotGameJar LegacyFabricRuntime QuiltFabricApiResolver
J05 S13 | Заголовок, значок, сопоставление классов и повторное использование | GameWindowPresentation WindowTitleAdapterCache WindowTitleAdapter WindowTitleInstance WindowTitleMappingService WindowTitleSettings
I07 I08 | Выбор, поставка и проверка Java | JavaRuntimeCatalog PortableJavaRuntimeService RuntimeCatalogJava
I14 | Forge, старые JAR, версии и установщик | LegacyForgeClientJar LegacyForgeInstaller
I10 I11 | Учёт файлов и выбор версии загрузчика | LoaderInstallationFiles LoaderVersionResolver
I07 B13 | Каталог, целостность и очистка общих компонентов | ManagedComponentService RuntimeComponentCleanup RuntimeComponentService
I09 I11 | Получение официального клиента | OfficialClientDownload
B09 | Переезд служебных каталогов и совместимость старых путей | PackRuntimeFolderMigration PortableRuntimeCache
I10 | Квитанции, переиспользование и разделяемые файлы | PackRuntimeLoaderReuse PackRuntimeState SharedRuntimeStore
I06 J03 | Рецепт ИИ, локальный провайдер, план загрузки и резерв памяти | LocalAiDownloadPlanning LocalAiMemorySizing LocalAiProvisioning LocalAiRecipe
B06 | Состояния старта, приоритет и остановка задач | LauncherSession MainWindowStartup StartupPreparationPriority
B05 | Единственный экземпляр и повторная активация | SingleInstanceGuard
P11 | Сохранение дальности и пользовательских параметров | DrawDistanceSettings
U07 J03 J04 | Оценка памяти, пределы оборудования и обратная связь | MeasuredMemory MemoryRecommendation MemorySizing PackMemoryProfile VideoMemoryProfile
S06 U06 | Правила имени, первый запуск и редактирование | NicknameRule FirstRunNickname
P06 B07 | Версии настроек, запись и восстановление | PersistenceWrite SettingsSchema
U02 | Размещение и восстановление главного окна | WindowPlacement
S05 S06 | Идентификаторы, псевдонимы и профили | E4steamIdentity LegacyIdentityRegistry PortableIdentityRegistry SteamIdentityPrimitives SteamIdentityService
S12 S14 | Версии транспорта, совместимость и выбор компонентов | ForgeHandshakeAdapter IdentityAdapterTransportCache LegacySteamComponentCatalog SteamComponentCatalog SteamTransportMod SteamWorldSharing
S13 S14 | Адаптеры Java, проверки байткода, имена и предварительная проверка | IdentityAdapterAgainstInstalledPacks IdentityAdapterAsmPackaging IdentityAdapterContentBoundary IdentityAdapterExtraction IdentityAdapterIntermediary IdentityAdapterMappingService IdentityAdapterNamedRuntime IdentityAdapterPreflightClassSources IdentityPreflightDiagnostics LegacyIdentityAdapterPreparation
S14 S15 | Контракты игрового адаптера и согласование сетевых состояний | IdentityAdapterChunkPacing IdentityAdapterDiscoveryFallback IdentityAdapterGuestMovementHelper IdentityAdapterGuestMovement IdentityAdapterLanAutoPublish IdentityAdapterLanRedirectCoexistence IdentityAdapterLanReturn IdentityAdapterLanTransportGuard IdentityAdapterModernLanEntry IdentityAdapterPauseReporting IdentityAdapterPerPlayerChunks IdentityAdapterProfileNames IdentityAdapterSteamDiscoveryBehavior IdentityAdapterSteamDiscovery IdentityAdapterSteamLanEntry
S09 S10 | Маршрутизация, кадры, ограничения скорости и отключение | PeerConnectionRouter SendRateGovernor
S07 S08 | Появление, состояние, видимость и исчезновение собеседника | PeerDeparture PeerVisibility SteamPresence
S11 U08 | Скин, локальная выдача, старые форматы и контракты Java | PortableSkinSignature SelectedSkinHandoff SkinCompatibility SkinEndpointPort SkinWidthCeiling SkinWithoutSteam IdentityAdapterModernSkin IdentityAdapterPlayerInfoSkin
S01 S02 S03 | Подготовка Steam, доступность и восстановление | SteamBootstrap SteamRecoveryPolicy
U03 U04 U05 | Ресурсы, фон, типографика и геометрия | BackdropSurfaceBorder DesignTokens LauncherAssets WindowCanvas
V06 | Размеры, положение и поведение диалогов | DialogLayout NoticeDialog
U10 | Выпадающие списки и выбор | DropDownPreloadPlacement ListOrder
U11 U12 | Плавная прокрутка, анимации и длинные подписи | FluentControlMotion NameMarquee SmoothScrolling
V03 V04 V08 | Каталог, прокрутка карточек и переходы дерева | LibraryPreviewScroll LibraryTreeMotion
U05 V01 S08 W09 | Секции окна, представление собеседников, отчёты и доступность | PeerDiagnosticUiAndDiscovery
S04 V01 | Доступность действий при запуске и отсутствии Steam | SteamGatedControls
U09 V01 | Тексты кнопок, скорость и индикаторы операций | PlayButtonCaption TransferProgressLine TransferRateTracker UpdateProgressLine
U01 U03 V08 | Первый кадр, подготовка изображений и скрытых контролов | PreparedImagePreload PreparedStaticRendering PreparedWindowBackdrop RenderingStartup UiPreload UiPreparationLayout
R06 V02 | История и источник изменений | ChangelogRemote Changelog
R01 R02 | Получение релизов, перенаправления и резервный источник | GitHubReleaseTransport
R03 R04 R05 | Ревизия, условия обновления, повтор и целостность цепочки | LauncherReleaseAsset UpdateChainIdentity UpdateCheckRetry
W03 W04 | Сопоставление профилей и поддержка старых и вложенных форматов | LegacyWorldPlayer NestedWorldPlayer WorldSteamSchema
W04 | Сохранение NBT, незавершённые транзакции и восстановление мира | NbtStringCodec ProfileFileTransactionRecovery WorldGenSettingsGuard
W01 W02 | Сохранения, принадлежность мира и сеанс запуска | SavesFolder WorldBuildClaim WorldBuildOwnership WorldBuildStamping WorldLaunchSession
W07 | Сопоставление каталогов точек | XaeroMultiplayerFolderResolver
W06 | Темп и ограничения передачи | TransferPacing
W05 | Передача мира, архивы, согласие и завершение операции | WorldTransferArchive WorldTransferHandshake WorldTransferLifecycle WorldTransferStorage
"""
AUDIT = {
    "CachedRealJdk": ("I08", "Реальный кеш JDK, установка, проверка, повтор и ремонт"),
    "PackSyncCancellation": ("I02 I03", "Отмена первой установки и ремонта"),
    "ReportProtocol": ("W09", "Отказ, разрыв и отмена отправки отчёта"),
    "SkinProtocol": ("S11", "Передача, отказ и прерванный запрос скина"),
    "Updater": ("R03 R04 R05", "Полная загрузка, отмена, установка, перезапуск и откат"),
}
SPECIFIC = {
    "OuterResourcesAndPacketKeepTheProductIdentityWithoutTheUnusedSdkApphost":
        ("B01 B03 B11 B12", "Ресурсы EXE и вложенная VerifyPlaytimeObserver с перезапуском"),
    "NativeUpdaterWaitsForTheOuterProcessAndRestartsTheVerifiedReplacementAtItsPortableRoot":
        ("R05 B07", "Ожидание старого процесса и перезапуск проверенной замены"),
    "LogRotationLeavesOldArchivesForIdleRetention":
        ("B08 B12 B14", "Ротация и сохранение файла времени при уборке"),
    "MainWindowXaml_HostsTheChangelogInTheRightColumn":
        ("U05 V02", "Место истории в окне"),
    "ModAddonAndLibraryLinksOpenTheirOwnPagesWithoutChangingExpansion":
        ("P02 V05", "Переход по ссылке сохраняет раскрытие"),
    "UnsafeProjectPageCannotReplaceTheVerifiedCatalogue":
        ("P01 V05", "Отказ неподходящему адресу при обновлении каталога"),
    "AllSeedModsHaveProjectPagesAndOldCachedMetadataUsesTheSameOfflineLinks":
        ("P02 V05", "Резервные ссылки для прежнего кеша"),
    "LibraryFitsRealControlsAndTreeExpansionSurvivesNavigation":
        ("V03 V04", "Раскрытие дерева после возврата в библиотеку"),
    "NewPackIsDiscoveredOnceAndPlayChecksTheCurrentManifest":
        ("P01 I01", "Обновление манифеста по нажатию Играть"),
    "FilteredDisplayCountsNeverReplaceThePublishedNativeMemoryCount":
        ("P02 J03", "Отдельный счётчик для расчёта памяти"),
    "RemovingAnOfflineCardAlsoClosesItsDetailPage":
        ("P03 V03", "Скрытие удалённой карточки при автономной работе"),
    "AddDoesNotDownloadAndRemovalSurvivesSettingsReload":
        ("P03 P06", "Членство без загрузки и повторное чтение настроек"),
    "MigrationKeepsInstalledAndSelectedButAnEmptyListStaysEmpty":
        ("P03 P06", "Миграция списка и явно пустой выбор"),
    "EveryInstalledPack_SurvivesTheRealPreflight":
        ("S13 S14", "Требуются установка, JDK и адаптер. Допустим ранний выход без проверки JAR"),
}


def require(value, message):
    if not value:
        raise ValueError(message)


def report(path, count):
    raw = path.read_bytes()
    require(len(raw) < 16 << 20 and b"<!DOCTYPE" not in raw, "Unexpected TRX format")
    doc = ElementTree.fromstring(raw)
    counters = doc.find("./{*}ResultSummary/{*}Counters")
    require(counters is not None and all(int(counters.get(k)) == count
            for k in ("total", "executed", "passed")), f"Expected {count} successful tests")
    tests = {}
    for unit in doc.findall("./{*}TestDefinitions/{*}UnitTest"):
        test_id = unit.get("id")
        require(str(UUID(test_id)) == test_id and test_id not in tests, "Duplicate TRX definition")
        method = unit.find("{*}TestMethod")
        tests[test_id] = (unit.find("{*}Execution").get("id"), method.get("className"), method.get("name"))
    rows = []
    for result in doc.findall("./{*}Results/{*}UnitTestResult"):
        test_id, display = result.get("testId"), result.get("testName")
        execution, cls, method = tests.pop(test_id)
        require(result.get("executionId") == execution and result.get("outcome") == "Passed",
                "TRX case missing or not passed")
        require(display.startswith(cls + "." + method) and cls.startswith("Minecraft.Tests."),
                "Unknown case naming convention")
        rows.append((test_id, display, cls, method))
    require(len(rows) == count and not tests, "Incomplete TRX")
    return sorted(rows)


def git(*args, data=None):
    return subprocess.check_output(["git", *args], cwd=ROOT, input=data)


def declarations(revision):
    # Read blobs directly. No checkout, build or dependency on local line endings.
    files = [p for p in git("ls-tree", "-r", "--name-only", "-z", revision, "Program.Tests")
             .decode().split("\0") if p.endswith(".cs")]
    request = "".join(f"{revision}:{p}\n" for p in files)
    stream = BytesIO(git("cat-file", "--batch", data=request.encode()))
    index = {}
    counts = Counter()
    for path in files:
        size = int(stream.readline().split()[-1])
        text = stream.read(size).decode("utf-8-sig")
        stream.read(1)
        entries = list(re.finditer(r"(?m)^[ \t]*\[(?:Xunit\.)?(Fact|Theory|FunctionalAuditFact)\b", text))
        for i, entry in enumerate(entries):
            stop = entries[i + 1].start() if i + 1 < len(entries) else len(text)
            method = re.compile(r"(?m)^ *public\s+(?:static\s+)?(?:async\s+)?(?:void|Task|ValueTask)\s+(\w+)\s*\(")
            hit = method.search(text, entry.end(), stop)
            require(hit is not None, f"Unparsed declaration in {path}")
            cls = Path(path).stem
            require(re.search(r"\bclass\s+" + re.escape(cls) + r"\b", text), "Class/file mismatch")
            key = cls, hit.group(1)
            require(key not in index, f"Duplicate declaration in {path}")
            line = text.count("\n", 0, hit.start()) + 1
            index[key] = (path, line, entry.group(1))
            counts[entry.group(1)] += 1
    require(counts == {"Fact": 1228, "Theory": 257, "FunctionalAuditFact": 7}, "Unexpected test attributes")
    return index


def scopes():
    codes = set(re.findall(r"(?m)^\| \*\*([A-Z]\d\d)\*\*", (DOCS / "IMPLEMENTATION.md").read_text("utf-8")))
    routes = {}
    for line in SCOPES.strip().splitlines():
        ids, purpose, classes = line.split(" | ")
        for cls in classes.split():
            require(cls not in routes, f"Duplicate route for {cls}")
            routes[cls] = ids, purpose
    for ids, _ in [*routes.values(), *AUDIT.values(), *SPECIFIC.values()]:
        require(set(ids.split()) <= codes, f"Missing IMPLEMENTATION group in {ids}")
    return routes


def disclosure(cls, text):
    # Keep the runner's string (including locale, escapes and ellipses).
    # Entire sensitive rows are suppressed, never write raw XML or diagnostics.
    if not text:
        return {}
    require(text.startswith("(") and text.endswith(")"), "Unexpected argument syntax")
    row = {}
    if "···" in text:
        row["short"] = True
    private = cls in {
        "FirstRunNickname", "NicknameRule", "SteamIdentityPrimitives", "SteamIdentityService",
        "LegacyIdentityRegistry", "LegacyWorldPlayer", "TerraFirmaCatalogRename",
        "XaeroMultiplayerFolderResolver",
    }
    if private or re.search(r"(?i)https?://|@|<\w+>|[a-z]:[/\\]|[\"'](?:/|\\\\)|steamId:", text):
        row["masked"] = True
    else:
        row["args"] = text[1:-1]
    return row


def generate(full, release, adapters):
    approved = json.dumps([full, release, adapters], separators=(",", ":"), ensure_ascii=False).encode()
    require(sha256(approved).hexdigest() == APPROVED,
            "Profile or arguments changed. Review new cases and redactions before exporting.")
    require(set(release) <= set(full) and set(adapters) <= set(full), "Profile case absent in Full")
    release_ids = {row[0] for row in release}
    adapter_ids = {row[0] for row in adapters}
    base, current = declarations(ORIGIN), declarations(REFERENCE)
    routes = scopes()
    grouped = defaultdict(list)
    for test_id, display, cls, name in full:
        args = display[len(cls + "." + name):]
        profiles = "F" + ("R" if test_id in release_ids else "") + ("A" if test_id in adapter_ids else "")
        case = {"id": test_id, "profiles": profiles, **disclosure(cls.split(".")[-1][:-5], args)}
        grouped[cls, name].append(case)
    require({c.split(".")[-1][:-5] for c, _ in grouped} == {*routes, "FunctionalAudit"}, "Incomplete area mapping")
    counts = Counter(name for _, name in grouped)
    require(all(counts[name] == 1 for name in SPECIFIC), "Ambiguous or missing method override")
    methods = []
    for (cls, name), rows in sorted(grouped.items()):
        short = cls.split(".")[-1]
        key = short.removesuffix("Tests")
        ids, purpose = (next(area for prefix, area in AUDIT.items() if name.startswith(prefix))
                        if key == "FunctionalAudit" else routes[key])
        ids, purpose = SPECIFIC.get(name, (ids, purpose))
        origin = RENAMED.get(name, name)
        path, line, kind = base.pop((short, origin))
        file, at, category = current.pop((short, name))
        require(path == file and kind == category and (kind == "Theory" or len(rows) == 1),
                "Declaration shape changed")
        record = {
            "method": cls + "." + origin,
            "source": f"{SOURCE}{ORIGIN}/{path}#L{line}",
            "kind": kind,
            "groups": ids.split(),
            "contract": purpose,
        }
        if key in {"SkinWidthCeiling", "PeerDiagnosticUiAndDiscovery", "PortableFormat", "ReleaseWorkflow"}:
            record["revisedFile"] = f"{SOURCE}{REFERENCE}/{file}#L{at}"
        if name != origin:
            record["runMethod"] = cls + "." + name
        record["cases"] = rows
        methods.append(record)
    require(not base and not current, "Declarations without cases")
    return methods


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("full", "release", "adapters-full"):
        parser.add_argument("--" + flag, type=Path, required=True)
    parser.add_argument("--check", action="store_true", help="Compare with the tracked inventory, write nothing")
    args = parser.parse_args()
    reports = [report(args.full, 2419), report(args.release, 742), report(args.adapters_full, 256)]
    methods = generate(*reports)
    cases = [case for method in methods for case in method["cases"]]
    summary = {
        "testSource": ORIGIN, "comparisonSource": REFERENCE,
        "approvedProfilesSha256": APPROVED,
        "profiles": {"F": "Full", "R": "Release", "A": "AdaptersFull"},
        "status": "Passed in C# profiles only. Groups are review scopes, not Rust results.",
        "methods": len(methods), "cases": len(cases),
        "short": sum("short" in c for c in cases),
        "masked": sum("masked" in c for c in cases),
        "byProfile": dict(sorted(Counter(c["profiles"] for c in cases).items())),
    }
    def dump(obj):
        return json.dumps(obj, ensure_ascii=False, separators=(",", ":"))

    text = '{"summary":' + dump(summary) + ',\n"methods":[\n' + ",\n".join(map(dump, methods)) + "\n]}\n"
    if args.check:
        require(OUTPUT.read_text("utf-8") == text, "Inventory differs from the reviewed TRX and source")
    else:
        OUTPUT.write_text(text, encoding="utf-8", newline="\n")
    print(dump(summary))
    print("UTF-8 LF:", len(text.encode()), "bytes, SHA256", sha256(text.encode()).hexdigest())


if __name__ == "__main__":
    main()
