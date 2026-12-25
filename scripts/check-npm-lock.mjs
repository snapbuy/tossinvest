#!/usr/bin/env node
// package-lock.json 검사: 허용한 라이선스인지, npm 공식 저장소에서 오는지, 무결성 해시가 있는지.
// 취약점은 `npm audit`이 따로 검사한다. 설치 없이 잠금 파일만 읽는다.
//   node scripts/check-npm-lock.mjs [package-lock.json]
import { readFileSync } from "node:fs";

const LICENSES = new Set(["MIT", "Apache-2.0", "ISC", "BSD-2-Clause", "BSD-3-Clause", "0BSD"]);
// 오픈소스 라이선스가 아니지만 쓰기로 한 패키지 (로컬 개발 도구이고 배포물에 들어가지 않음)
const EXCEPTIONS = [/^@anthropic-ai\/claude-code(-[a-z0-9-]+)?$/];

const file = process.argv[2] ?? new URL("../package-lock.json", import.meta.url);
const { packages } = JSON.parse(readFileSync(file, "utf8"));
const problems = [];
let count = 0;
for (const [path, p] of Object.entries(packages)) {
  if (path === "") continue; // 이 저장소 자신
  count++;
  const name = path.split("node_modules/").pop();
  if (!LICENSES.has(p.license) && !EXCEPTIONS.some((r) => r.test(name))) {
    problems.push(`${name}: 허용하지 않은 라이선스 (${p.license ?? "표시 없음"})`);
  }
  if (!p.resolved?.startsWith("https://registry.npmjs.org/")) {
    problems.push(`${name}: npm 공식 저장소가 아닌 곳에서 받음 (${p.resolved ?? "주소 없음"})`);
  }
  if (!p.integrity?.startsWith("sha512-")) problems.push(`${name}: sha512 무결성 해시 없음`);
}
if (problems.length) {
  console.error(problems.join("\n"));
  process.exit(1);
}
console.log(`npm 패키지 ${count}개: 라이선스·출처·무결성 이상 없음`);
