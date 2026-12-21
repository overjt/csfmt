class Csfmt < Formula
  desc "Native pure-Rust C# formatter, linter, metadata reader, and LSP server"
  homepage "https://github.com/overjt/csfmt"
  version "0.1.3"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.3/csfmt-aarch64-apple-darwin.tar.gz"
      sha256 "65668e1bc9daf4089e13492ad395624ec1c4dc7a7ec3d3b27b4dbe3f2e1be6b9"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.3/csfmt-x86_64-apple-darwin.tar.gz"
      sha256 "bb72ef4a672ef19d93418a21d438b3451ca5b19148afc6628d0fd93cd60a3612"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.3/csfmt-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "a532aaab8de8f6f099a24119aba01a37465d0a72d956a42ac12f178896e02ca7"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.3/csfmt-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "802ce02116e04931edabb9991d04a65199ad94a0108838e952ba3c9506c2ad77"
    end
  end

  def install
    bin.install "csfmt"
  end

  test do
    system "#{bin}/csfmt", "--version"
  end
end
