{
  pkgs ? import (fetchTarball {
    url = "https://github.com/NixOS/nixpkgs/archive/f3a73bcf5d1c5b75a66cf35a48957e30d41d647a.tar.gz";
    sha256 = "1w9mxci1wr015v8cgmqibwwb6nx9lqpi51jimkl61fylhbn7snx9";
  }) { },
}:
let
  compiler = pkgs.rustc.unwrapped;
  llvm = compiler.llvm.lib;
in
pkgs.rustPlatform.buildRustPackage {
  pname = "rust-ai-lint";
  version = "0.2.0";
  src = ./.;
  cargoLock = {
    lockFile = ./Cargo.lock;
    outputHashes = {
      "genemichaels-lib-0.12.0" = "sha256-9QMUCgDyCaxF0rvCmb+EHZ3D8OyysbAzXP4WBmgxe58=";
    };
  };

  RUSTC_BOOTSTRAP = 1;
  RUSTFLAGS = "-L native=${llvm}/lib";

  nativeBuildInputs = [ pkgs.makeWrapper ];

  postInstall = ''
    wrapProgram $out/bin/rust-ai-lint \
      --prefix LD_LIBRARY_PATH : "${compiler}/lib:${llvm}/lib" \
      --prefix PATH : "${pkgs.lib.makeBinPath [ pkgs.cargo pkgs.rustc ]}"
  '';

  doCheck = false;

  meta = {
    description = "Convention checker that runs inside the rust compiler";
    mainProgram = "rust-ai-lint";
  };
}
