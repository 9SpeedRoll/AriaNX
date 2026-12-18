#include "ReleaseCatalog.hpp"
#include <cassert>
#include <iostream>

int main() {
    using namespace artemis::updater;
    using json = nlohmann::json;
    ReleaseList list;
    auto legacy = json{{"name", "Artemis-Switch.nro"}, {"state", "uploaded"},
                       {"size", 100}, {"url", "https://api.github.com/repos/9SpeedRoll/AriaNX/releases/assets/1"}};
    auto current = legacy;
    current["name"] = "AriaNX.nro";
    current["size"] = 200;
    json release = {{"tag_name", "v1.5.35"}, {"assets", json::array({legacy, current})}};
    appendReleases(list, json::array({release, release}));
    assert(list.versions.size() == 1 && list.versions.front().assetSize == 200);
    release["tag_name"] = "v1.5.30";
    release["assets"] = json::array({legacy});
    release["draft"] = true;
    appendReleases(list, json::array({release}));
    assert(list.versions.size() == 1);
    release["draft"] = false;
    appendReleases(list, json::array({release}));
    assert(list.versions.size() == 2 && list.versions.back().assetSize == 100);
    if (std::cin.peek() != EOF) {
        ReleaseList actual;
        auto page = json::parse(std::cin);
        appendReleases(actual, page);
        std::cout << actual.versions.size() << " compatible releases out of " << page.size() << '\n';
        assert(!actual.versions.empty());
    }
}
