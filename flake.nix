{
  description = "MailerSend CLI - command-line interface for the MailerSend API";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    # Release notes and versions for `just release`. It keeps its own nixpkgs:
    # v0.4.1 needs Go 1.26, newer than the Go in this flake's nixpkgs.
    vesnik.url = "github:nklmilojevic/vesnik/v0.4.1";
  };

  outputs = { self, nixpkgs, flake-utils, vesnik }:
    let
      version = "3.3.0";

      # Map nix system to Rust target triples (cargo-dist artifact naming)
      systemMap = {
        "x86_64-linux" = "x86_64-unknown-linux-gnu";
        "aarch64-linux" = "aarch64-unknown-linux-gnu";
        "x86_64-darwin" = "x86_64-apple-darwin";
        "aarch64-darwin" = "aarch64-apple-darwin";
      };

      # SHA256 hashes for each platform (updated by CI on release)
      hashes = {
        "x86_64-linux" = "sha256-Fil7jnZo+2GtNSF/tggl87sgZTBHZfwfG9807eKvrBM=";
        "aarch64-linux" = "sha256-7tE6teTq+Osvc/8peBfP62Juta5nBIEAvhEPmeA6G3g=";
        "x86_64-darwin" = "sha256-j2qatW0dxJRdb/WX5QyFDF0VnEv5xdro/5bhNmdEtkE=";
        "aarch64-darwin" = "sha256-bi5ZywKaS/vPLXHNnKXtASUc/W48ezfKiGs+tgGCPTA=";
      };
    in
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = import nixpkgs { inherit system; };
        target = systemMap.${system} or (throw "Unsupported system: ${system}");

        mailersend = pkgs.stdenv.mkDerivation {
          pname = "mailersend";
          inherit version;

          src = pkgs.fetchurl {
            url = "https://github.com/mailersend/mailersend-cli/releases/download/v${version}/mailersend-${target}.tar.gz";
            sha256 = hashes.${system};
          };

          # cargo-dist tarballs unpack to a directory named after the archive
          sourceRoot = "mailersend-${target}";

          nativeBuildInputs = [ pkgs.installShellFiles ];

          installPhase = ''
            runHook preInstall
            install -Dm755 mailersend $out/bin/mailersend
            runHook postInstall
          '';

          # Only on darwin: the linux release binaries are not patched for Nix, so they
          # cannot run in the build sandbox.
          postInstall = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
            installShellCompletion --cmd mailersend \
              --bash <($out/bin/mailersend completion bash) \
              --fish <($out/bin/mailersend completion fish) \
              --zsh <($out/bin/mailersend completion zsh)
          '';

          meta = with pkgs.lib; {
            description = "Command-line interface for the MailerSend API";
            homepage = "https://github.com/mailersend/mailersend-cli";
            license = licenses.mit;
            mainProgram = "mailersend";
            platforms = builtins.attrNames systemMap;
          };
        };
      in
      {
        packages = {
          inherit mailersend;
          default = mailersend;
        };

        devShells.default = pkgs.mkShell {
          buildInputs = with pkgs; [
            cargo
            rustc
            rustfmt
            clippy
            lefthook
            gitleaks
            just
          ] ++ [ vesnik.packages.${system}.default ];
        };
      }
    );
}
