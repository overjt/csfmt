class Csfmt < Formula
  desc "Native pure-Rust C# formatter, linter, metadata reader, and LSP server"
  homepage "https://github.com/overjt/csfmt"
  version "0.1.1"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.1/csfmt-aarch64-apple-darwin.tar.gz"
      sha256 "25ee4316362204d5021357e13f7ea0152f4d2d926a4783f7dbbd7b6ac1546f6d"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.1/csfmt-x86_64-apple-darwin.tar.gz"
      sha256 "9439dc6734a8b86762cb906521a1e8cc7d2510350e41ee3150c2911624846c66"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.1/csfmt-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "4b903e18d732f1e0d094a32fd1fa605cb0370c094ea8a2296499c30de51780b6"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.1/csfmt-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "d8ecf0450a36bc5f14580bc58aa992c069ae7bad4e962ce90b594a5f32f5d500"
    end
  end

  def install
    bin.install "csfmt"
  end

  test do
    system "#{bin}/csfmt", "--version"
  end
end
