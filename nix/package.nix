{ lib, rustPlatform }:
rustPlatform.buildRustPackage {
  pname = "agentcfg";
  version = (lib.importTOML ../Cargo.toml).package.version;

  # Only what the build needs, so that a change in the docs doesn't cause a rebuild.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
    ];
  };
  cargoLock.lockFile = ../Cargo.lock;

  # CI runs the tests. Here they would only make every rebuild slower.
  doCheck = false;

  meta = {
    description = "Keep the global config of coding agents in sync from a git repo";
    homepage = "https://github.com/JuanDelPueblo/agentcfg";
    mainProgram = "agentcfg";
    platforms = lib.platforms.linux;
  };
}
