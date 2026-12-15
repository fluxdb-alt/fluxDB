cask "fluxdb" do
  arch arm: "arm64", intel: "x64"

  version "0.1.22"
  sha256 arm:   "17c56c2069321661261f3c7b4f3ca1535e9ff86e9554833051abdab5a5e8f436",
         intel: "48e1293db346f2b5c3eccd1348426e390d3d0a0bd2f23db5b7540be93190b031"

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
