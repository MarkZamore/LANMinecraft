"""Compile an isolated single-player UI probe. Never change the release sources."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from play_matrix import MC, RUN, PROJECT, TARGET, MATRIX, digest, plain, identity, require

PACK = "Minecraft Java Edition"
OUTPUT = RUN / "desktop-qa.exe"
PROFILE = MC / "Personal/settings.json"
DEPLOYED = MC.parent / "LANMinecraft.exe"
MARKER = MC.parent / ".desktop-qa"

# QA-only entry point. It must not run from the repository root, from a
# player's installation or from the staging area before --install.
GUARD = r'''
    let exe = std::env::current_exe().unwrap();
    let root = exe.parent().unwrap();
    if !(root.ends_with(r"artifacts\agent-runs\rust-migration\runtime\Игра QA")
        && std::fs::read(root.join(".desktop-qa")).as_deref().ok() == Some(&b"lm-desktop-qa"[..])
        && std::fs::read(root.join(".runtime-qa")).as_deref().ok() == Some(&b"lm-runtime-qa"[..])) {
        std::process::exit(3);
    }
'''

# No Online service, no listener, no presence updates, no friends in the UI.
# Verify SDK connectivity and use a synthetic account in the game.
SESSION = r'''
        let sdk = lm_steam::SteamClient::connect(dll).map_err(anyhow::Error::msg)?;
        ensure!(sdk.ready());
        let network = sdk.network();
        let who = lm_steam::Account::new(
            SteamId::new(76_561_197_960_265_729).unwrap(), "ExamplePlayer".to_owned());
        drop(sdk);
        self.network_event(OnlineEvent::Connected(who, network))?;
        log(&self.mc, "Desktop QA Steam SDK ready");
        Ok(())
'''

# Skip just the in-game Steam transport in the synthetic instance, after
# regular preparation and integrity checking. Move it outside mods so this
# test cannot send game traffic to an online friend. No user paths allowed.
QUICKPLAY = r'''
        ensure!(root.ends_with(r"artifacts\agent-runs\rust-migration\runtime\Игра QA\Minecraft"));
        ensure!(instance == &root.join(r"Personal\Instances\Minecraft Java Edition"));
        ensure!(self.request.nickname == "ExamplePlayer");
        let world = safe_join(root, Path::new(r"Worlds\Minecraft Java Edition\QuickPlay-QA"))?;
        fs::create_dir(&world)?;
        desktop_seed::seed(&world, "26.3")?;
        ensure!(fs::canonicalize(instance.join("saves/QuickPlay-QA"))? == fs::canonicalize(&world)?);
        let mods = safe_join(instance, Path::new("mods"))?;
        for entry in fs::read_dir(&mods)? {
            let entry = entry?;
            let name = entry.file_name();
            let lower = name.to_string_lossy().to_lowercase();
            ensure!(entry.file_type()?.is_file() && lower.ends_with(".jar"));
            if lower.starts_with("e4steam-") {
                let target = safe_join(instance, Path::new("desktop-qa-transport.jar"))?;
                ensure!(!target.try_exists()?);
                fs::rename(safe_join(&mods, Path::new(&name))?, target)?;
            }
        }
        let options = safe_join(instance, Path::new("options.txt"))?;
        let mut text = fs::read_to_string(&options).unwrap_or_default();
        text.push_str("\nguiScale:1\npauseOnLostFocus:false\nmusic:0.0\nsound:0.0\nsoundCategory_master:0.0\n");
        lm_io::write_atomic(&options, text.as_bytes())?;
        self.command.arg("--quickPlaySingleplayer").arg("QuickPlay-QA");
'''


def edit(path, old, new):
    text = path.read_text("utf-8")
    require(text.count(old) == 1, f"Unexpected source in {path.name}")
    path.write_text(text.replace(old, new), encoding="utf-8")


def build():
    require(not OUTPUT.exists(), "An existing QA binary needs review")
    # Stage only build inputs. Cargo artifacts are shared, but the temporary
    # binary has a distinct name and cannot displace the release executable.
    inputs = subprocess.check_output([
        "git", "ls-files", "-z", "--", "Rust", "Program/Changelog.md",
        "Program/Assets/Fonts", "Program/Assets/icon.ico", "Program/app.manifest",
        "Program/LibrarySeed/catalog.json", "Program/Resources/Fabric",
        "Program/Resources/legacyfabric-1.6.4-0.18.2.json", "tools/desktop-components.lock.json",
    ], cwd=PROJECT).decode("utf-8").strip("\0").split("\0")
    with tempfile.TemporaryDirectory(prefix="qa-compile-", dir=plain(RUN)) as tmp:
        for rel in inputs:
            dest = Path(tmp) / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(plain(PROJECT / rel), dest)
        rust = Path(tmp) / "Rust"
        app = rust / "crates/launcher"
        src = app / "src"
        edit(app / "Cargo.toml", 'name = "LANMinecraft"', 'name = "desktop-qa"')
        edit(src / "main.rs", "fn main() {", "fn main() {" + GUARD)
        for name in ("SingleInstance", "ShowWindow"):
            edit(src / "native.rs", "LANMinecraft." + name, "LANMinecraft.IsolatedProbe." + name)
        online = src / "online.rs"
        fragment = online.read_text("utf-8")
        start = fragment.index("        let mut online = Online::start(")
        end = fragment.index("    }\n    fn network_event", start)
        edit(online, fragment[start:end], SESSION)
        runtime = rust / "crates/runtime/src"
        edit(runtime.parent / "Cargo.toml", '[dev-dependencies]\nflate2 = "1"',
             'flate2 = "1"\n\n[dev-dependencies]')
        world = (runtime / "qa_world.rs").read_text("utf-8")
        # Identical synthetic world to the two-pass lm-runtime checks.
        seed = world[:world.index("#[derive(Debug, PartialEq)]")]
        (runtime / "desktop_seed.rs").write_text(
            seed.replace("fn seed(", "pub(super) fn seed("), encoding="utf-8")
        process = runtime / "process.rs"
        insert = "        let console = Arc::new(Mutex::new(Console::new(instance)?));"
        edit(process, insert, QUICKPLAY + insert)
        edit(process, "impl PreparedGame {",
             '#[path = "desktop_seed.rs"]\nmod desktop_seed;\nimpl PreparedGame {')
        env = dict(os.environ, CARGO_TARGET_DIR=str(RUN / "target"))
        subprocess.run(["cargo", "build", "--offline", "--locked", "-j", "2",
                        "-p", "lanminecraft", "--bin", "desktop-qa"],
                       cwd=rust, env=env, check=True)
        artifact = plain(TARGET / "debug/desktop-qa.exe")
        with artifact.open("rb") as source, OUTPUT.open("xb") as out:
            shutil.copyfileobj(source, out)
        require(digest(OUTPUT) == digest(artifact), "QA binary changed")
        print("desktop-qa sha256", digest(OUTPUT))


def install(sha):
    require(digest(OUTPUT) == sha.lower(), "Unexpected binary")
    p = plain(MC / "Personal")
    require(not list(plain(p / "ClientSessions").glob("*.json")), "Active sessions")
    worlds = plain(MC / "Worlds") / PACK
    if not os.path.lexists(worlds):
        worlds.mkdir()
    require(not list(plain(worlds).iterdir()), "Expected empty world folder")
    for path in (PROFILE, MARKER, DEPLOYED, p / "time.json",
                 plain(MC / "Packs") / PACK, plain(p / "Instances") / PACK):
        require(not os.path.lexists(path), "Existing file or folder " + path.name)
    pin = json.loads(plain(MATRIX).read_text("utf-8-sig"))["minecraft-3"]
    require(pin["name"] == PACK and pin["revision"] == "a34b2c07857c6294f1fa9f8ad4d1419af727c7d1",
            "Review new game inputs first")
    settings = dict(schemaVersion=12, playerName="ExamplePlayer",
                    maxMemoryGb=4, memorySettingIsTheHeap=True, memoryIsGlobal=True,
                    clientRelativePath=PACK, addedPackRelativePaths=[PACK],
                    ll8LocalVisibilityMigrated=True)
    with OUTPUT.open("rb") as source, DEPLOYED.open("xb") as dest:
        shutil.copyfileobj(source, dest)
    require(digest(DEPLOYED) == sha.lower(), "Bad copy")
    with PROFILE.open("x", encoding="utf-8") as file:
        json.dump(settings, file)
    with MARKER.open("xb") as file:
        file.write(b"lm-desktop-qa")
    print("Desktop fixture ready", digest(DEPLOYED))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    flags = parser.add_mutually_exclusive_group(required=True)
    flags.add_argument("--build", action="store_true")
    flags.add_argument("--install", metavar="SHA256")
    args = parser.parse_args()
    identity()
    if args.build:
        build()
    else:
        install(args.install)
