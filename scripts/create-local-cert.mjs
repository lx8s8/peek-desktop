import {
  chmodSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { randomBytes } from "node:crypto";
import { spawnSync } from "node:child_process";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";

if (process.platform !== "darwin") {
  console.error("该脚本仅用于 macOS 创建本地免费自签名代码签名证书。");
  process.exit(1);
}

const commonName = process.argv[2]?.trim() || "Peek Desktop Local Signer";
const outputDir = resolve(".local-certs");
const keychainPath = join(homedir(), "Library/Keychains/login.keychain-db");

function run(cmd, args, { capture = false } = {}) {
  const res = spawnSync(cmd, args, {
    encoding: "utf8",
    stdio: capture ? "pipe" : "inherit",
  });
  if (res.error || res.status !== 0) {
    const detail = (res.stderr || res.stdout || "").trim();
    throw Error(`${cmd} 执行失败${detail ? `：${detail}` : ""}`);
  }
  return res.stdout?.trim() ?? "";
}

const existing = run("security", ["find-identity", "-v", "-p", "codesigning"], {
  capture: true,
});
if (existing.includes(`"${commonName}"`)) {
  console.log(`钥匙串中已存在代码签名证书「${commonName}」，可直接用于打包：`);
  console.log(`  PEEK_MACOS_SIGN_IDENTITY="${commonName}" pnpm package:local`);
  process.exit(0);
}

const work = mkdtempSync(join(tmpdir(), "peek-local-cert-"));
try {
  const confPath = join(work, "codesign.cnf");
  const keyPath = join(work, "signer.key");
  const certPath = join(work, "signer.crt");
  const p12Path = join(work, "signer.p12");
  const p12Password = randomBytes(18).toString("base64url");

  writeFileSync(
    confPath,
    [
      "[req]",
      "distinguished_name = req_distinguished_name",
      "x509_extensions = v3_codesign",
      "prompt = no",
      "",
      "[req_distinguished_name]",
      `CN = ${commonName}`,
      "O = Peek Desktop Local",
      "",
      "[v3_codesign]",
      "basicConstraints = critical, CA:false",
      "keyUsage = critical, digitalSignature",
      "extendedKeyUsage = critical, codeSigning",
      "subjectKeyIdentifier = hash",
    ].join("\n"),
    "utf8",
  );

  run("openssl", [
    "req",
    "-x509",
    "-newkey",
    "rsa:2048",
    "-sha256",
    "-days",
    "3650",
    "-nodes",
    "-keyout",
    keyPath,
    "-out",
    certPath,
    "-config",
    confPath,
  ]);

  run("openssl", [
    "pkcs12",
    "-export",
    "-legacy",
    "-out",
    p12Path,
    "-inkey",
    keyPath,
    "-in",
    certPath,
    "-passout",
    `pass:${p12Password}`,
    "-name",
    commonName,
  ]);

  mkdirSync(outputDir, { recursive: true });
  const publicCerPath = join(outputDir, "Peek-Desktop-Local-Signer.cer");
  run("openssl", [
    "x509",
    "-in",
    certPath,
    "-outform",
    "DER",
    "-out",
    publicCerPath,
  ]);

  const savedP12Path = join(outputDir, "Peek-Desktop-Local-Signer.p12");
  run("cp", [p12Path, savedP12Path]);
  chmodSync(savedP12Path, 0o600);

  run("security", [
    "import",
    p12Path,
    "-k",
    keychainPath,
    "-P",
    p12Password,
    "-T",
    "/usr/bin/codesign",
    "-T",
    "/usr/bin/security",
  ]);

  console.log("\n已成功生成并导入 10 年期免费自签名代码签名证书：");
  console.log(`  证书名称：${commonName}`);
  console.log(`  导出公钥（团队共享可双击信任）：${publicCerPath}`);
  console.log(`  导出私钥（CI 可选，已 .gitignore 保护）：${savedP12Path}`);
  console.log(`  私钥导入密码（仅显示一次）：${p12Password}`);
  console.log("\n下一步（只需操作一次，以后所有版本升级免重勾辅助功能）：");
  console.log(
    `  1. 在「钥匙串访问」→ 登录 → 我的证书中找到「${commonName}」，双击展开「信任」将「代码签名」设为「始终信任」`,
  );
  console.log("  2. 本机使用该证书打包：");
  console.log(
    `     PEEK_MACOS_SIGN_IDENTITY="${commonName}" pnpm package:local`,
  );
  console.log(
    "  3. 若希望 GitHub Actions 统一用此证书签名，可在仓库 Secrets 配置：",
  );
  console.log(
    "     PEEK_MACOS_SELF_SIGNED_P12（base64）、PEEK_MACOS_SELF_SIGNED_PASSWORD、PEEK_MACOS_SIGN_IDENTITY",
  );
} finally {
  rmSync(work, { recursive: true, force: true });
}
