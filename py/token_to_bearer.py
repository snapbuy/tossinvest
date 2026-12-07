from pathlib import Path

TOKEN_FILE = Path.home() / ".config/tossinvest/access_token"

def get_access_token():
    return TOKEN_FILE.read_text().strip()

headers = {
    "Authorization": f"Bearer {get_access_token()}",
    "Content-Type": "application/json"
}
