# Homebrew formula template for the submilli/homebrew-tap tap.
#
# Rendered for a release by scripts/render_homebrew_formula.py, which fills the
# version and per-asset SHA-256 placeholders from the release's SHA256SUMS. An
# optional block (between BEGIN/END OPTIONAL markers) is kept only when the
# release publishes every asset it names. The tap's Formula/submilli.rb is
# generated from this file by .github/workflows/cli-distribution.yml; change
# this template rather than the rendered copy.
class Submilli < Formula
  desc "Run agent-written TypeScript under Blueprint-defined permissions"
  homepage "https://submilli.ai"
  version "@VERSION@"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/submilli/submilli-runtime/releases/download/v@VERSION@/submilli-aarch64-apple-darwin"
      sha256 "@SHA256:submilli-aarch64-apple-darwin@"

      resource "submilli-server" do
        url "https://github.com/submilli/submilli-runtime/releases/download/v@VERSION@/submilli-server-aarch64-apple-darwin"
        sha256 "@SHA256:submilli-server-aarch64-apple-darwin@"
      end
    end

    on_intel do
      url "https://github.com/submilli/submilli-runtime/releases/download/v@VERSION@/submilli-x86_64-apple-darwin"
      sha256 "@SHA256:submilli-x86_64-apple-darwin@"

      resource "submilli-server" do
        url "https://github.com/submilli/submilli-runtime/releases/download/v@VERSION@/submilli-server-x86_64-apple-darwin"
        sha256 "@SHA256:submilli-server-x86_64-apple-darwin@"
      end
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/submilli/submilli-runtime/releases/download/v@VERSION@/submilli-x86_64-unknown-linux-musl"
      sha256 "@SHA256:submilli-x86_64-unknown-linux-musl@"

      resource "submilli-server" do
        url "https://github.com/submilli/submilli-runtime/releases/download/v@VERSION@/submilli-server-x86_64-unknown-linux-musl"
        sha256 "@SHA256:submilli-server-x86_64-unknown-linux-musl@"
      end
    end
    # @BEGIN OPTIONAL@

    on_arm do
      url "https://github.com/submilli/submilli-runtime/releases/download/v@VERSION@/submilli-aarch64-unknown-linux-musl"
      sha256 "@SHA256:submilli-aarch64-unknown-linux-musl@"

      resource "submilli-server" do
        url "https://github.com/submilli/submilli-runtime/releases/download/v@VERSION@/submilli-server-aarch64-unknown-linux-musl"
        sha256 "@SHA256:submilli-server-aarch64-unknown-linux-musl@"
      end
    end
    # @END OPTIONAL@
  end

  def install
    # Each download is a bare executable named after its release asset, and a
    # bare download carries no execute bit.
    cli = Dir["submilli-*"].first
    chmod 0755, cli
    bin.install cli => "submilli"
    resource("submilli-server").stage do
      server = Dir["submilli-server-*"].first
      chmod 0755, server
      bin.install server => "submilli-server"
    end
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/submilli --version")
    assert_match version.to_s, shell_output("#{bin}/submilli-server --version")
  end
end
