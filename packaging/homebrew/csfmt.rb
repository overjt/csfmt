class Csfmt < Formula
  desc "Native pure-Rust C# formatter, linter, metadata reader, and LSP server"
  homepage "https://github.com/overjt/csfmt"
  version "0.1.4"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.4/csfmt-aarch64-apple-darwin.tar.gz"
      sha256 "bb42c1bf085f0af75d2e9abc2a62b3f5be8e2c58e39409bf6244a0c8fa17046b"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.4/csfmt-x86_64-apple-darwin.tar.gz"
      sha256 "b26367c2761e6d1fa7c065228cc2b0a1eea33859ccde89a085d7a987e0add3b8"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.4/csfmt-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "0097a3bd7892c82391e9f440db8840624eef0573395ef6f4ffd2644177cb569a"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.4/csfmt-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "e4223999a24925a212f92abac74a8383e33a921c2685d85fd3ab8914d485a9cc"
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
