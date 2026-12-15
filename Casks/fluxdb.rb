cask "fluxdb" do
  arch arm: "arm64", intel: "x64"

  version "0.1.22-http.1"
  sha256 arm:   "3afdbf93186ac9f792511a2da5126ac78d15b8a0b04713dd50796aaafc340262",
         intel: "1177486871027cbc492156612322747e7c641ce18c3fc26009e4633fe5d0f671"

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
