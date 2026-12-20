class Csfmt < Formula
  desc "Native pure-Rust C# formatter, linter, metadata reader, and LSP server"
  homepage "https://github.com/overjt/csfmt"
  version "0.1.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.0/csfmt-aarch64-apple-darwin.tar.gz"
      # Replace with the SHA256 from SHA256SUMS.txt on release
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.0/csfmt-x86_64-apple-darwin.tar.gz"
      # Replace with the SHA256 from SHA256SUMS.txt on release
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.0/csfmt-aarch64-unknown-linux-gnu.tar.gz"
      # Replace with the SHA256 from SHA256SUMS.txt on release
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.0/csfmt-x86_64-unknown-linux-gnu.tar.gz"
      # Replace with the SHA256 from SHA256SUMS.txt on release
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end
  end

  def install
    bin.install "csfmt"
  end

  test do
    system "#{bin}/csfmt", "--version"
  end
end
