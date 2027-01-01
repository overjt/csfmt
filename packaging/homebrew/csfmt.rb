class Csfmt < Formula
  desc "Native pure-Rust C# formatter, linter, metadata reader, and LSP server"
  homepage "https://github.com/overjt/csfmt"
  version "0.1.5"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.5/csfmt-aarch64-apple-darwin.tar.gz"
      sha256 "64b28cda461630ce57b5fc17003f28a5d61ae77ae691f8567318d065d9400a81"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.5/csfmt-x86_64-apple-darwin.tar.gz"
      sha256 "598501dcf90d7267d014de2253af0725b0c21f841186b63275e9e0ec9bbd27c4"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.5/csfmt-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "f1f02f54837e2d10041c3b00b0803ab52185634c36e117fe366749fd457ba038"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.5/csfmt-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "e1cd033fe5660fc4ee0dc09e754471177c399dc3a6ce81f030b7da582dd96c9d"
    end
  end

  def install
    bin.install "csfmt"
    doc.install "THIRD-PARTY-NOTICES.md"
  end

  test do
    system "#{bin}/csfmt", "--version"
  end
end
