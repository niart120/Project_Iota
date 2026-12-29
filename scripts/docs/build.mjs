import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";

const site = "../../target/site";
const source = "../../docs/openapi.json";
mkdirSync(site, { recursive: true });
copyFileSync(source, site + "/openapi.json");

// Redoc の数値表示では int64 の上限が丸まる。HTML 用だけ原文の十進表記を使う。
const display = JSON.parse(readFileSync(source, "utf8"), (key, value, context) => {
  if (typeof value === "number" && Number.isInteger(value) && !Number.isSafeInteger(value)) {
    if (key !== "maximum") throw new Error("表示できない整数: " + context.source);
    return context.source;
  }
  if (value?.type === "integer" && typeof value.maximum === "string") {
    const limit = "上限は `" + value.maximum + "`。";
    value.description = value.description
      ? value.description.endsWith("。")
        ? value.description + limit
        : value.description + " " + limit
      : limit;
    delete value.maximum;
  }
  return value;
});
const input = "../../target/redoc-input.json";
writeFileSync(input, JSON.stringify(display));

execFileSync(process.execPath, [
  "node_modules/@redocly/cli/bin/cli.js", "build-docs", input,
  "--inlineBundle", "--openapi.disableTelemetry=true", "--openapi.jsonSamplesExpandLevel=5",
  "--template", "page.hbs",
  "--templateOptions.revision", process.env.GITHUB_SHA || "main",
  "--templateOptions.version", process.env.GITHUB_REF_TYPE === "tag" ? process.env.GITHUB_REF_NAME : "開発版",
  "-o", site + "/index.html",
], { stdio: "inherit" });
