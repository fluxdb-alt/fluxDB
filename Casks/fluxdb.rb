cask "fluxdb" do
  arch arm: "arm64", intel: "x64"

  version "0.1.23"
  sha256 arm:   "d0888c71de9a345c955c9fad8f8077431201ebf85e14ea74962afcb5fc6a009b",
         intel: "3771edb615e6b5bf7d4b75cf0a01d8fdd8603f6770f566b203f4e3518bb1fe91"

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
