cask "fluxdb" do
  arch arm: "arm64", intel: "x64"

  version "0.1.21"
  sha256 arm:   "222e186ed6b793b96c7d5aa92d4148a915c84478cc634ac0f1b2225a2d71ac3f",
         intel: "36d0f2d6752f2e26e0f0378671c4890f5043650f96e471b9551c0ce833ac42f5"

  url "https://github.com/fluxdb-alt/fluxDB/releases/download/v#{version}/FluxDB-#{version}-macos-#{arch}.dmg"
  name "FluxDB"
  desc "Native cross-platform SQL client for SQL, MongoDB and Redis"
  homepage "https://github.com/fluxdb-alt/fluxDB"

  app "FluxDB.app"

  # 应用为 ad-hoc 签名、未公证，直接打开会被 Gatekeeper 判为「已损坏」。
  # 清除下载隔离属性；只在自建 tap 中使用，官方 cask 不接受该做法。
  postflight do
    system_command "/usr/bin/xattr",
                   args: ["-dr", "com.apple.quarantine", "#{appdir}/FluxDB.app"],
                   must_succeed: false
  end

  zap trash: [
    "~/Library/Application Support/fluxdb",
  ]
end
