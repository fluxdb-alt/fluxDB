cask "fluxdb" do
  arch arm: "arm64", intel: "x64"

  version "0.1.24"
  sha256 arm:   "f7dda0eb21a33fefe9da9854a2602d8afb48e01973106b919fa19c2c9e938801",
         intel: "11f1d465b6385a5a8852f29cbe8b4feb4b0f965a0bd315536e2f096ff9a52d5c"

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
