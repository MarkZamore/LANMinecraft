"""Check the committed two-pass report or merge newly verified JVM results."""
import argparse
import json
from pathlib import Path
import re


def require(ok, message):
    if not ok:
        raise ValueError(message)


def read(path):
    return json.loads(path.read_text("utf-8-sig"))


args = argparse.ArgumentParser()
args.add_argument("--collect", action="store_true", help="merge results from the owned fixture")
args.add_argument("--complete", action="store_true", help="require every pinned pack")
options = args.parse_args()
project = Path(__file__).resolve().parents[2]
docs = project / "Program/Docs/RustMigration"
pins = read(docs / "PACK-MATRIX-SHA256.json")
target = docs / "GAME-MATRIX.json"
summary = docs / "GAME-MATRIX.md"
data = read(target)
ref = read(Path(__file__).parent / "clayblock558/result.json")
if options.collect:
    from play_matrix import RUNTIME, plain, identity
    identity()
    for path in sorted(RUNTIME.glob("minecraft-*-*.json")):
        result = read(plain(path))
        key = result["id"]
        require(path.name.startswith(key + "-") and key in pins, path.name)
        if key == "minecraft-7" and "profile" not in result:
            require(data[key]["sha256"] == result["sha256"], "Unknown profile")
            result["profile"] = data[key]["profile"]
        data[key] = result
require(data.keys() <= pins.keys(), "Unrecognized receipt")
if options.complete:
    require(data.keys() == pins.keys(), "Missing receipts " + str(pins.keys() - data.keys()))

rows = []
out = {}
for key, pin in pins.items():
    num = key.split("-")[1]
    prefix = f"| {num} | {pin['name']} |"
    if key not in data:
        rows.append(prefix + " — | — | — |")
        continue
    d = data[key]
    require((d["id"], d["name"], d["revision"], d["packHash"])
            == (key, pin["name"], pin["revision"], pin["hash"]), key + " pin")
    x, y = d["worlds"]
    require(x["world"] == y["world"] and x["mode"] == y["mode"]
            and x["pass"] == 1 and y["pass"] == 2, key + " sessions")
    require(x["sha256"] != y["sha256"] and y["ticks"] > x["ticks"] > 0, key + " progress")
    digests = [x["sha256"], y["sha256"], d["sha256"]]
    if d.get("logSHA256"):
        digests.append(d["logSHA256"])
        errors = [m for a in d.get("shutdown", []) for m in a if not m.startswith("Saving ")]
        require(not errors, key + " shutdown " + str(errors))
    elif key == "minecraft-22":
        require(d["revision"] == ref["packRevision"] and d["shutdown"] == ref["rustLogs"],
                "Clayblock comparison")
        for log in [*d["shutdown"], ref["reference"]]:
            require(log["allDimensionsSaved"] and log["allChunksSaved"]
                    and log["soulUnloadAfterSave"], "Clayblock save order")
            digests.append(log["logSha256"])
    else:
        raise ValueError(key + " missing session log digest")
    require(all(re.fullmatch("[0-9a-fA-F]{64}", h) for h in digests), key + " SHA-256")
    mode = "QuickPlay" if x["mode"] == "quickplay" else x["mode"]
    rows.append(prefix + f" {mode} | {x['ticks']} | {y['ticks']} |")
    out[key] = d

report="""# Вход, сохранение и повторное открытие мира

В реестре подтверждены две отдельные сессии для **COUNT из 25** ревизий [закреплённого каталога](PACK-MATRIX-SHA256.json). Каждая строка с числами соответствует двум запускам игры на Java с реальными модами. Столбцы показывают игровое время из сохранённого уровня в тиках. Прочерк означает отсутствие двух подтверждённых сохранений именно на указанной ревизии. [Проверки установки и ремонта](PACK-MATRIX.md) учитываются отдельно.

| ID | Сборка | Вход | После выхода | После повторного входа и выхода |
|---:|---|---|---:|---:|
""".replace("COUNT",str(len(data)))+"\n".join(rows)+"""

## Метод

[Сценарий](../../../tools/RustGameQa/README.md) проверяет живой манифест, исходную ревизию и хеш совместимости. На новых версиях QuickPlay получает только начальные метаданные синтетического мира. Игра создаёт чанки и данные игрока. Для старых версий отдельный тестовый агент вызывает штатные методы клиента и не входит в поставку. Между процессами сверяется SHA-256 закрытого уровня. При повторном запуске новая отметка времени должна быть больше предыдущей, а хеш должен измениться. Результаты относятся к коротким проверкам сохранения. Прохождение заданий, продолжительная игра и все варианты генераторов в них не входят.

В [реестре](GAME-MATRIX.json) сохранены хеши тестовых EXE, сборок и файлов уровня. Время работы процессов включает загрузку, вход и выход. Для первых запусков, выполненных до автоматического сбора контрольных сумм журналов и маркеров завершения, есть отдельное [описание](RUNTIME-CHECKS.md). Результаты на более ранних локальных ревизиях Minecraft Java Edition и Adventure in Orbit в счётчик не включаются.

## Обнаруженные проблемы

- В TerraFirma Rebirth 2 при повторном использовании координат игрового окна Java остановилась на записи журнала. Windows Wait Chain Traversal показал синхронное ожидание ответа от главного потока Java в коде восстановления окна. Дамп этого же потока показал запись из Log4j в FileOutputStream. Теперь SetWindowPlacement получает [флаг асинхронной обработки](https://learn.microsoft.com/windows/win32/api/winuser/ns-winuser-windowplacement). Исходные размеры и координаты сохранены.
- В Clayblock при выгрузке конфигурации после записи мира дважды возникло исключение Soul Gravestone 1.0.2. Тот же стек получен с командой запуска публичной DLL 558 в изолированной копии. [Контрольное сравнение](../../../tools/RustGameQa/clayblock558/result.json) фиксирует порядок сохранения чанков и исключения. Оба сохранения подтверждены. Ошибка мода остаётся в журнале.
- В Antimatter Chemistry Reforged на Forge 47.4.10 при первом открытии тестового мира появился запрос об экспериментальных настройках. После сверки PID и окна команда «Продолжить» направлена только окну тестовой JVM. Повторного запроса не было. Проверка классов через javap показала, что оба пути входа вызывают WorldOpenFlows. Сам запрос создаёт ForgeHooksClient.createWorldConfirmationScreen. Фильтр сборки обрабатывает ванильные классы и пропускает этот класс Forge. Аргумент подключения принадлежит сборке. Его передача соответствует 558. Поведение этого диалога на EXE 558 отдельно не измерялось. Код поставки сборки и настройки игрока не менялись.
"""

if options.collect:
    target.write_text(json.dumps(out, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    summary.write_text(report, encoding="utf-8")
else:
    require(report == summary.read_text("utf-8-sig"), "Report does not match GAME-MATRIX.json")
print(f"Verified {len(data)}/{len(pins)} world pairs")
