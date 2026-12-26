# Daytona 샌드박스 조회 / 삭제
#
# 실행: uv run --with 'daytona[v0-sdk]' scripts/daytona/sandboxes.py <명령>
#   list                     샌드박스 목록 (기본)
#   delete <id|name> ...     지정한 샌드박스 삭제
#   delete --all             전체 삭제
#   -y / --yes               삭제 확인 질문 생략
#
# API 키는 DAYTONA_API_KEY 환경변수(~/.zshrc)에서 읽는다.

import argparse
import os
import sys

from daytona import Daytona, DaytonaConfig


def client():
    api_key = os.environ.get("DAYTONA_API_KEY")
    if not api_key:
        sys.exit("DAYTONA_API_KEY 환경변수가 없습니다. `source ~/.zshrc` 후 다시 실행하세요.")
    return Daytona(DaytonaConfig(api_key=api_key)).v0


def fmt(s):
    state = getattr(s.state, "value", s.state)
    created = (s.created_at or "")[:19].replace("T", " ")
    name = s.name if s.name and s.name != s.id else "-"  # 이름 미지정이면 ID와 같음
    return f"{s.id:<38} {name:<24} {str(state):<12} {s.cpu}cpu/{s.memory}GB  {created}"


def cmd_list(d):
    boxes = list(d.list())
    if not boxes:
        print("샌드박스가 없습니다.")
        return
    print(f"{'ID':<38} {'NAME':<24} {'STATE':<12} {'RESOURCES':<11}  CREATED")
    for s in boxes:
        print(fmt(s))
    print(f"\n총 {len(boxes)}개")


def cmd_delete(d, targets, delete_all, yes):
    if delete_all:
        boxes = list(d.list())
    elif targets:
        boxes = []
        for t in targets:
            try:
                boxes.append(d.get(t))
            except Exception as e:
                print(f"찾을 수 없음: {t} ({e})", file=sys.stderr)
    else:
        sys.exit("삭제할 샌드박스 ID/이름을 주거나 --all을 쓰세요.")

    if not boxes:
        print("삭제할 샌드박스가 없습니다.")
        return

    print("삭제 대상:")
    for s in boxes:
        print("  " + fmt(s))
    if not yes:
        ans = input(f"{len(boxes)}개를 삭제할까요? 되돌릴 수 없습니다. [y/N] ").strip().lower()
        if ans not in ("y", "yes"):
            print("취소했습니다.")
            return

    failed = 0
    for s in boxes:
        try:
            d.delete(s, wait=True)
            print(f"삭제됨: {s.id}")
        except Exception as e:
            failed += 1
            print(f"삭제 실패: {s.id} ({e})", file=sys.stderr)
    if failed:
        sys.exit(1)


def main():
    p = argparse.ArgumentParser(description="Daytona 샌드박스 조회/삭제")
    sub = p.add_subparsers(dest="cmd")
    sub.add_parser("list", help="샌드박스 목록")
    pd = sub.add_parser("delete", help="샌드박스 삭제")
    pd.add_argument("targets", nargs="*", help="샌드박스 ID 또는 이름")
    pd.add_argument("--all", action="store_true", help="전체 삭제")
    pd.add_argument("-y", "--yes", action="store_true", help="확인 질문 생략")
    args = p.parse_args()

    d = client()
    if args.cmd == "delete":
        cmd_delete(d, args.targets, args.all, args.yes)
    else:
        cmd_list(d)


if __name__ == "__main__":
    main()
