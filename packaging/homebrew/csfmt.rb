class Csfmt < Formula
  desc "Native pure-Rust C# formatter, linter, metadata reader, and LSP server"
  homepage "https://github.com/overjt/csfmt"
  version "0.1.2"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.2/csfmt-aarch64-apple-darwin.tar.gz"
      sha256 "689dd2ce2b29d3443822a0479304ba04383a591096d513607109c396ac896729"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.2/csfmt-x86_64-apple-darwin.tar.gz"
      sha256 "f10aef48457808626c0091275c4c002f4109e9e2a272bb8b21e2875f615bbc10"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.2/csfmt-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "c5ff1f453caf4270afa643fa64735a2f4343ea9393ad0dc57815202758f17662"
    end

    on_intel do
      url "https://github.com/overjt/csfmt/releases/download/v0.1.2/csfmt-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "602e43cdf91710642279fedc19afff9318ab3509daeea75f0386e62b2dd14295"
    end
  end

  def install
    bin.install "csfmt"
  end

  test do
    system "#{bin}/csfmt", "--version"
  end
end
