class Csfmt < Formula
  desc "Native pure-Rust C# formatter, linter, metadata reader, and LSP server"
  homepage "https://github.com/overjt/csfmt"
  version "0.1.0"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.0/csfmt-aarch64-apple-darwin.tar.gz"
      sha256 "358281921f51c40122b0fb27eaad01fecf14e5caff355404dae4370cb808de27"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.0/csfmt-x86_64-apple-darwin.tar.gz"
      sha256 "4763415631b8e9279ea52b8fb3e330b83454894cae043ad0bcec0519f3499912"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.0/csfmt-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "abaf3a4baa9160eb6f77e5f2d2b0bae25f588d6a509f6e807726d5d5560004ef"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.0/csfmt-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "707c640a4e46b9f0969dc2f3273016cca863583cc0868c8d848ed1a0075c615e"
    end
  end

  def install
    bin.install "csfmt"
  end

  test do
    system "#{bin}/csfmt", "--version"
  end
end
