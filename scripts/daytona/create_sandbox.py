# Daytona 샌드박스를 만들고 Hello World 실행
# 실행: uv run --with 'daytona[v0-sdk]' scripts/daytona/create_sandbox.py
#   (SDK 2.x는 daytona.v0.* 사용에 v0-sdk extra가 필요)

# Import the Daytona SDK
import os
import sys

from daytona import Daytona, DaytonaConfig

# API 키는 환경변수(DAYTONA_API_KEY, ~/.zshrc에서 export)에서 읽는다 — 코드에 직접 적지 말 것
api_key = os.environ.get("DAYTONA_API_KEY")
if not api_key:
    sys.exit("DAYTONA_API_KEY 환경변수가 없습니다. `source ~/.zshrc` 후 다시 실행하세요.")

# Define the configuration
config = DaytonaConfig(api_key=api_key)

# Initialize the Daytona client
daytona = Daytona(config)

# Create the Sandbox instance
sandbox = daytona.v0.create()

# Run code
response = sandbox.process.code_run('print("Hello World")')
print(response.result)
