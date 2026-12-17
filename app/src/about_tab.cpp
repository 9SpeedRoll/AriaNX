#include "about_tab.hpp"
#include "SwitchAutoUpdater.hpp"
#include <fmt/core.h>

#include <utility>

#ifdef __SWITCH__
#include <switch.h>
#endif

using namespace brls;

void openWebpage(std::string url) {
    Application::getPlatform()->openBrowser(std::move(url));
}

AboutTab::AboutTab() {
    this->inflateFromXMLRes("xml/tabs/about.xml");

    ThemeVariant variant = Application::getThemeVariant();
    std::string themePart =
        variant == brls::ThemeVariant::DARK ? "_dark" : "_light";

    versionLabel->setSubtitle(fmt::format(
        fmt::runtime("about/version"_i18n), APP_VERSION));

#ifdef __SWITCH__
    checkUpdate->setText("Check for Update");
    checkUpdate->setDetailText(fmt::format("v{}", APP_VERSION));
    checkUpdate->addGestureRecognizer(new TapGestureRecognizer(checkUpdate));
    checkUpdate->registerClickAction([this](View*) {
        if (updateBusy) {
            return true;
        }
        updateBusy = true;
        checkUpdate->setDetailText("Checking...");
        auto aliveGuard = alive;

        artemis::updater::checkForUpdateAsync(
            [this, aliveGuard](const artemis::updater::ReleaseInfo& info) {
                if (!*aliveGuard) {
                    return;
                }
                if (!info.error.empty()) {
                    updateBusy = false;
                    checkUpdate->setDetailText("Check failed");
                    auto* dlg = new brls::Dialog(
                        fmt::format("Update check failed:\n{}", info.error));
                    dlg->addButton("OK", [] {});
                    dlg->open();
                    return;
                }
                if (!info.available) {
                    updateBusy = false;
                    checkUpdate->setDetailText(
                        fmt::format("Up to date ({})", info.tag));
                    return;
                }

                updateBusy = false;
                checkUpdate->setDetailText(
                    fmt::format("Available: {}", info.tag));

                std::string prompt = fmt::format(
                    "Update {} is available (current: v{}).\n"
                    "Target: {}\n\n"
                    "Download and install now?",
                    info.tag, APP_VERSION, artemis::updater::currentNroPath());
                auto* dlg = new brls::Dialog(prompt);
                dlg->addButton("Cancel", [] {});
                dlg->addButton("Install", [this, aliveGuard, info]() {
                    if (*aliveGuard) {
                        if (updateBusy) {
                            return;
                        }
                        updateBusy = true;
                        checkUpdate->setDetailText("Downloading 0%");
                    }
                    artemis::updater::downloadAndInstallAsync(
                        info,
                        [this, aliveGuard](int pct) {
                            if (*aliveGuard) {
                                checkUpdate->setDetailText(
                                    fmt::format("Downloading {}%", pct));
                            }
                        },
                        [this, aliveGuard, tag = info.tag](
                            const artemis::updater::InstallResult& res) {
                            if (*aliveGuard) {
                                updateBusy = false;
                            }
                            if (!res.ok) {
                                if (*aliveGuard) {
                                    checkUpdate->setDetailText("Install failed");
                                }
                                auto* errDlg = new brls::Dialog(fmt::format(
                                    "Update install failed:\n{}", res.error));
                                errDlg->addButton("OK", [] {});
                                errDlg->open();
                                return;
                            }

                            if (*aliveGuard) {
                                checkUpdate->setDetailText(
                                    fmt::format("Installed {}", tag));
                            }
                            auto* doneDlg = new brls::Dialog(fmt::format(
                                "Installed {} to:\n{}\n\n"
                                "Relaunch now to load the new version?",
                                tag, res.installedPath));
                            doneDlg->addButton("Later", [] {});
                            doneDlg->addButton(
                                "Relaunch",
                                [path = res.installedPath]() {
                                    if (!artemis::updater::relaunchUpdatedNro(
                                            path)) {
                                        auto* manualDlg = new brls::Dialog(
                                            "Update installed, but your loader "
                                            "does not support auto-relaunch.\n"
                                            "Please close and reopen Artemis "
                                            "Switch manually.");
                                        manualDlg->addButton("OK", [] {});
                                        manualDlg->open();
                                    }
                                });
                            doneDlg->open();
                        });
                });
                dlg->open();
            });
        return true;
    });
#else
    checkUpdate->setVisibility(brls::Visibility::GONE);
#endif

    std::string githubLink = "https://github.com/antoinebou12/Artemis-Switch";
    github->addGestureRecognizer(new TapGestureRecognizer(github));
    github->title->setText("about/link_github"_i18n);
    github->subtitle->setText(githubLink);
    github->image->setImageFromRes("img/links/github" + themePart + ".png");
    github->registerClickAction([githubLink](View* view) {
        openWebpage(githubLink);
        return true;
    });

    std::string moonlightSwitchLink =
        "https://github.com/XITRIX/Moonlight-Switch";
    moonlightSwitch->addGestureRecognizer(
        new TapGestureRecognizer(moonlightSwitch));
    moonlightSwitch->title->setText("about/link_moonlight_switch"_i18n);
    moonlightSwitch->subtitle->setText(moonlightSwitchLink);
    moonlightSwitch->image->setImageFromRes(
        "img/links/github" + themePart + ".png");
    moonlightSwitch->registerClickAction([moonlightSwitchLink](View* view) {
        openWebpage(moonlightSwitchLink);
        return true;
    });

    std::string apolloLink = "https://github.com/ClassicOldSong/Apollo";
    apollo->addGestureRecognizer(new TapGestureRecognizer(apollo));
    apollo->title->setText("about/link_apollo"_i18n);
    apollo->subtitle->setText(apolloLink);
    apollo->image->setImageFromRes("img/links/github" + themePart + ".png");
    apollo->registerClickAction([apolloLink](View* view) {
        openWebpage(apolloLink);
        return true;
    });

    std::string artemisLink = "https://github.com/ClassicOldSong/moonlight-android";
    artemis->addGestureRecognizer(new TapGestureRecognizer(artemis));
    artemis->title->setText("about/link_artemis"_i18n);
    artemis->subtitle->setText(artemisLink);
    artemis->image->setImageFromRes("img/links/github" + themePart + ".png");
    artemis->registerClickAction([artemisLink](View* view) {
        openWebpage(artemisLink);
        return true;
    });

    std::string patreonLink = "https://www.patreon.com/xitrix";
    patreon->addGestureRecognizer(new TapGestureRecognizer(patreon));
    patreon->title->setText("about/link_patreon"_i18n);
    patreon->subtitle->setText(patreonLink);
    patreon->image->setImageFromRes("img/links/patreon.png");
    patreon->registerClickAction([patreonLink](View* view) {
        openWebpage(patreonLink);
        return true;
    });

    std::string gbatempLink =
        "https://gbatemp.net/threads/"
        "moonlight-switch-nvidia-game-stream-client.591408/";
    gbatemp->addGestureRecognizer(new TapGestureRecognizer(gbatemp));
    gbatemp->title->setText("about/link_gbatemp"_i18n);
    gbatemp->subtitle->setText(gbatempLink);
    gbatemp->image->setImageFromRes("img/links/gbatemp.png");
    gbatemp->registerClickAction([gbatempLink](View* view) {
        openWebpage(gbatempLink);
        return true;
    });
}

AboutTab::~AboutTab() { *alive = false; }

brls::View* AboutTab::create() { return new AboutTab(); }
