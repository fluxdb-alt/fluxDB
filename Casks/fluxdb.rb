cask "fluxdb" do
  arch arm: "arm64", intel: "x64"

  version "0.1.25"
  sha256 arm:   "0c049473c175ca1cba9de3541ff2f9220f19da6a97286d774bc469d080ad9d2f",
         intel: "8bde5568133124e1ff18b209fd09315344dde4b31ef664eff381d893a8eba1fa"

  url "https://github.com/fluxdb-alt/fluxDB/releases/download/v#{version}/FluxDB-#{version}-macos-#{arch}.dmg"
  name "FluxDB"
  desc "Native cross-platform SQL client for SQL, MongoDB and Redis"
  homepage "https://github.com/fluxdb-alt/fluxDB"

  app "FluxDB.app"

  # 应用为 ad-hoc 签名、未公证，直接打开会被 Gatekeeper 判为「已损坏」。
  # 清除下载隔离属性；只在自建 tap 中使用，官方 cask 不接受该做法。
  postflight_steps do
    run "/usr/bin/xattr",
        args: ["-dr", "com.apple.quarantine", "{{appdir}}/FluxDB.app"],
        must_succeed: false
  end

  zap trash: [
    "~/Library/Application Support/fluxdb",
  ]
end
