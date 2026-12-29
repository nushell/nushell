def main [--hosts: list<string>] {
    print ($hosts | str join "+")
}
