{
  description = "Glint IME — Linux Japanese IME (Rust core + Fcitx5 addon + on-device Mitsume conversion)";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/02c087f3fe673c9e317f206a627cb6b910336dbe";

  outputs = { nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };

      baseTools = [
        pkgs.rustc
        pkgs.cargo
        pkgs.cmake
        pkgs.ninja
        pkgs.pkg-config
        pkgs.python312
        pkgs.git
      ];

      fcitx5Dev = pkgs.qt6Packages.fcitx5-with-addons;

      makeShell = extra: pkgs.mkShell {
        packages = baseTools ++ extra;
        shellHook = ''
          export RUST_BACKTRACE=1
          export CARGO_TERM_COLOR=never
        '';
      };
    in {
      devShells.${system} = {
        default = makeShell [ ];
        wayland = makeShell [ pkgs.wayland pkgs.wayland-protocols pkgs.wayland-scanner pkgs.libxkbcommon pkgs.cairo pkgs.pango ];
        fcitx5 = makeShell [ fcitx5Dev pkgs.dbus pkgs.qt6.qtbase pkgs.wayland pkgs.wayland-protocols pkgs.wayland-scanner pkgs.cairo pkgs.pango pkgs.rustfmt ];
      };
    };
}
