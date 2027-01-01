#include "MainWindow.h"
#include "Branding.h"
#include <algorithm>
#include <functional>
#include <QDialog>
#include <QScopedValueRollback>
#include "Credentials.h"
#include "ProfileEditor.h"
#include "ConnectionIcons.h"
#include "SessionPane.h"
#include "FileBrowser.h"
#include "RdpWorker.h"
#include "SshWorker.h"
#include "VncWorker.h"
#include "SshHostKeyService.h"
#include "TerminalAppearanceService.h"
#include "DataPaths.h"
#include "QuickConnect.h"
#include "OptionsDialog.h"
#include "VncCertificates.h"
#include "Appearance.h"
#include <QAbstractButton>
#include "ThemeIcons.h"
#include "OpenH264.h"
#include "LocalShortcuts.h"
#include "Views.h"
#include "SessionFullscreenController.h"
#include "FullscreenWindow.h"
#include "DockAreaWidget.h"
#include "DockContainerWidget.h"
#include "FloatingDockContainer.h"
#include "ShellVisibility.h"
#include "UpdateCheck.h"
#include "AutoUpdate.h"
#include "Shell.h"
#include "DockManager.h"
#include "DockWidget.h"
#include "qttreepropertybrowser_p.h"
#include <QStyleHints>
#include <QDir>
#include <QActionGroup>
#include <QScrollBar>
#include <QCloseEvent>
#include <QFileInfo>
#include <QJsonArray>
#include <QJsonDocument>
#include <QMessageBox>
#include <QProgressDialog>
#include <QPushButton>
#include <QMouseEvent>
#include <QPainter>
#include <QToolBar>
#include <QWindow>
#include <QGuiApplication>
#include <QMenu>
#include <QPointer>
#include <QTimer>
#include <QStatusBar>
#include <QTreeWidget>
#include <QTreeWidgetItemIterator>
#include <QDialogButtonBox>
#include <QFormLayout>
#include <exception>

static QString qstr(const rust::String& s) { return QString::fromUtf8(s.data(), qsizetype(s.size())); }
static std::string bytes(const QString& s) { return s.toUtf8().toStdString(); }
static QIcon originalIcon(const QString& name) { return ThemeIcons::themed(QIcon(":/original/" + name)); }
#ifdef Q_OS_MACOS
QSize rmNativeTitleBarInset(QWidget* widget);
void rmNativeActivateFullscreenDirectly();
void rmNativeKeepHiddenAfterFullScreen(QWidget* widget);
void rmNativeHideOnThisSpace(QWidget* widget);
void rmNativeOnReopen(std::function<bool()> handler);
#endif

MainWindow::MainWindow(const QString& dataPath, bool testMode, QWidget* parent, std::shared_ptr<ClipboardEndpoint> clipboard, QString sshHostKeyPath, QString terminalAppearancePath, const QString& preferencesPath)
    : QMainWindow(parent), sshHostKeyPath_(std::move(sshHostKeyPath)), ui_(std::make_unique<ShellUi>()), core_(rm::detached_core()), dataPath_(dataPath), testMode_(testMode) {
    Branding::initialize();
    clipboardEndpoint_ = clipboard ? std::move(clipboard) : systemClipboardEndpoint();
    static const bool resources = [] { Q_INIT_RESOURCE(preview_icons); return true; }();
    Q_UNUSED(resources);
    // setupUi already creates the native window.
    DesktopView::prepareWindow(this);
    ui_->setupUi(this);
#ifdef Q_OS_MACOS
    if (QGuiApplication::platformName() != "cocoa") placeMenuBarInToolbar();
#else
    placeMenuBarInToolbar();
#endif
    setWindowTitle("CMRemote");
    // No bottom status strip; messages go to Notifications.
    statusBar()->hide();
    setWindowIcon(Branding::applicationIcon());
    ui_->notificationsList->clear(); ui_->notificationText->clear(); ui_->notificationDate->clear();
    ui_->connectionTree->setSelectionMode(QAbstractItemView::SingleSelection);
    editor_ = new ProfileEditor(ui_->configGrid);
    for (auto* action : findChildren<QAction*>()) {
        if (!action->objectName().startsWith("action")) continue;
        action->setEnabled(false); action->setToolTip("Unavailable in this milestone");
    }
    for (auto* action : {ui_->actionAddFolder, ui_->actionAddConnection, ui_->actionTreeConnect, ui_->actionTreeDelete,
         ui_->actionTreeRename, ui_->actionTabDisconnect, ui_->actionTabReconnect, ui_->actionExit, ui_->actionAbout,
         ui_->actionViewConnections, ui_->actionViewConfig, ui_->actionViewNotifications, ui_->actionViewQuickConnect,
         ui_->actionViewExternalTools, ui_->actionViewMultiSsh, ui_->actionExpandAll,
         ui_->actionCollapseAll, ui_->actionSort, ui_->actionShowHelp, ui_->actionCategorized, ui_->actionAlphabetical}) {
        action->setEnabled(true); action->setToolTip(action->text());
    }
    if (!terminalAppearancePath.isEmpty()) {
        terminalAppearance_ = new TerminalAppearanceService(std::move(terminalAppearancePath), this); appearanceStopped_ = false;
        connect(terminalAppearance_, &TerminalAppearanceService::applied, this, [this] {
            if (closeApproved_) return;
            for (auto* pane : sessionPages()) if (terminalProtocol(pane->target().protocol))
                if (auto* view = pane->findChild<TerminalView*>()) view->setAppearance(terminalAppearance_->current());
        });
        connect(terminalAppearance_, &TerminalAppearanceService::changed, this, [this] {
            if (!closeApproved_ && terminalAppearance_->ready() && !terminalAppearance_->error().isEmpty())
                notification("Terminal appearance: " + terminalAppearance_->error(), Notice::Warning);
        });
    }
    // Not in a menu bar: SSH context menus copy it to open Settings at the Terminal page.
    ui_->actionTerminalAppearance->setEnabled(true); ui_->actionTerminalAppearance->setToolTip("Font, colors and cursor for all terminals");
    connect(ui_->actionTerminalAppearance, &QAction::triggered, this, &MainWindow::showTerminalAppearance);
    ui_->actionAbout->setText("About CMRemote");
    ui_->actionTabDisconnect->setToolTip("Disconnect; keep this tab until Close");
    sizeQuickConnect(ui_->quickConnectControls, ui_->quickConnectCombo, ui_->quickConnectToolbar);
    ui_->quickConnectCombo->lineEdit()->setPlaceholderText("Hostname or IP");
    ui_->quickConnectCombo->setToolTip("Temporary target / address history; no profile is created");
    ui_->quickConnectButton->setToolTip("Open a temporary session; the arrow chooses the protocol");
    // Only protocols with a working backend are listed.
    auto* protocols = new QMenu(ui_->quickConnectButton); protocols->setObjectName("quickConnectProtocols"); protocols->setToolTipsVisible(true);
    auto* choices = new QActionGroup(protocols);
    for (const auto& [name, protocol] : std::initializer_list<std::pair<QString, QString>>{{"RDP", "rdp"}, {"VNC", "vnc"}, {"SSH", "ssh"}, {"SFTP", "sftp"}, {"FTP", "ftp"}, {"WinRM", "winrm"}, {"Telnet", "telnet"}, {"RAW", "raw"}, {"Serial", "serial"}}) {
        auto* action = protocols->addAction(name); action->setData(protocol); action->setCheckable(true); choices->addAction(action);
        action->setToolTip("Quick Connect with " + name + (telnetProtocol(protocol) ? " (unencrypted)" : protocol == "ftp" ? " (encrypted; enter ftp://host for a server without encryption)" : ""));
        connect(action, &QAction::triggered, this, [this, protocol] { setQuickConnectProtocol(protocol); });
    }
    // A serial port is easier to pick than to type.
    auto* ports = protocols->addMenu("Serial ports"); ports->setObjectName("quickConnectSerialPorts");
    connect(ports, &QMenu::aboutToShow, this, [this, ports] {
        ports->clear();
        for (const auto& port : SshWorker::serialPorts()) connect(ports->addAction(port), &QAction::triggered, this, [this, port] {
            setQuickConnectProtocol("serial"); ui_->quickConnectCombo->setCurrentText(port); ui_->quickConnectCombo->setFocus();
        });
        if (ports->isEmpty()) ports->addAction("No serial ports found")->setEnabled(false);
    });
    ui_->quickConnectButton->setMenu(protocols); setQuickConnectProtocol("rdp");
    // The globe lists every open file's folders and connections; choosing one connects it.
    auto* saved = new QMenu(ui_->savedConnectionsButton); saved->setObjectName("savedConnectionsMenu");
    ui_->savedConnectionsButton->setMenu(saved); ui_->savedConnectionsButton->setToolButtonStyle(Qt::ToolButtonIconOnly);
    ui_->savedConnectionsButton->setToolTip("Connections");
    connect(saved, &QMenu::aboutToShow, this, [this, saved] { rebuildConnectionsMenu(saved); });
    connect(ui_->quickConnectButton, &QToolButton::clicked, this, [this] { quickConnect(ui_->quickConnectCombo->currentText()); });
    connect(ui_->quickConnectCombo->lineEdit(), &QLineEdit::returnPressed, this, [this] { quickConnect(ui_->quickConnectCombo->currentText()); });
    connect(ui_->actionSaveAsConnection, &QAction::triggered, this, &MainWindow::saveAsConnection);
    auto* search = ui_->searchEdit->addAction(originalIcon("Search_16x.png"), QLineEdit::LeadingPosition); search->setObjectName("searchIcon"); search->setEnabled(false);
    for (auto* toolbar : {ui_->connectionsToolbar, ui_->configToolbar}) toolbar->setToolButtonStyle(Qt::ToolButtonIconOnly);
    ui_->actionAddFolder->setText("New folder"); ui_->actionSort->setText("Sort");
    auto* sort = new QMenu(this); ui_->actionSort->setMenu(sort);
    for (auto order : {Qt::AscendingOrder, Qt::DescendingOrder}) menuAction(sort, order == Qt::AscendingOrder ? "actionSortAscending" : "actionSortDescending", true, [this, order] { sortConnections(order); });
    qobject_cast<QToolButton*>(ui_->connectionsToolbar->widgetForAction(ui_->actionSort))->setPopupMode(QToolButton::InstantPopup);
    connect(ui_->actionAddFolder, &QAction::triggered, this, &MainWindow::addFolder);
    connect(ui_->actionAddConnection, &QAction::triggered, this, &MainWindow::addConnection);
    connect(ui_->actionTreeRename, &QAction::triggered, this, [this] { editor_->focusName(); });
    connect(ui_->actionTreeConnect, &QAction::triggered, this, [this] { connectSelected(false); });
    connect(ui_->actionTabDisconnect, &QAction::triggered, this, &MainWindow::disconnectCurrent);
    connect(ui_->actionTabReconnect, &QAction::triggered, this, &MainWindow::reconnectCurrent);
    connect(ui_->actionTreeDelete, &QAction::triggered, this, &MainWindow::deleteSelected);
    setupTreeActions();
    connect(ui_->actionExit, &QAction::triggered, this, &MainWindow::quit);
    connect(ui_->actionAbout, &QAction::triggered, this, [this] {
        const QString repository = Updates::Repository;
        auto* dialog = new QMessageBox(QMessageBox::NoIcon, "About CMRemote", "CMRemote — Cross-platform Multi Remote<br>"
            "<a href=\"" + repository + "\">" + repository + "</a>", QMessageBox::Ok, this);
        dialog->setObjectName("aboutDialog");
        dialog->setIconPixmap(Branding::applicationIcon().pixmap(QSize(64, 64), dialog->devicePixelRatioF()));
        dialog->setTextFormat(Qt::RichText); dialog->setTextInteractionFlags(Qt::TextBrowserInteraction);
        if (auto* label = dialog->findChild<QLabel*>("qt_msgbox_label")) label->setOpenExternalLinks(true);
        dialog->setAttribute(Qt::WA_DeleteOnClose); dialog->open();
    });
    ui_->actionCheckUpdates->setText("Check for Updates…"); ui_->actionCheckUpdates->setEnabled(true);
    ui_->actionCheckUpdates->setToolTip("Compare this version with the latest CMRemote release on GitHub");
    // macOS lists it in the application menu, under About.
    ui_->actionCheckUpdates->setMenuRole(QAction::ApplicationSpecificRole);
    connect(ui_->actionCheckUpdates, &QAction::triggered, this, &MainWindow::checkForUpdates);
    connect(editor_, &ProfileEditor::changed, this, &MainWindow::previewDraft);
    connect(editor_, &ProfileEditor::userCommitted, this, &MainWindow::queueAutoSave);
    connect(editor_, &ProfileEditor::modeChanged, this, &MainWindow::updateActions);
    connect(editor_, &ProfileEditor::helpChanged, this, [this](const QString& title, const QString& text) {
        if (!ui_->actionShowHelp->isChecked()) return;
        ui_->configHelpTitle->setText(title); ui_->configHelpText->setText(text);
    });
    connect(ui_->actionShowHelp, &QAction::toggled, this, [this](bool visible) { ui_->configHelp->setVisible(visible); if (visible) editor_->showHelp(); });
    connect(ui_->actionCategorized, &QAction::triggered, this, [this] { editor_->setCategorized(true); });
    connect(ui_->actionAlphabetical, &QAction::triggered, this, [this] { editor_->setCategorized(false); });
    ui_->actionCategorized->setEnabled(true); ui_->actionAlphabetical->setEnabled(true);
    ui_->actionCategorized->setToolTip(ui_->actionCategorized->text()); ui_->actionAlphabetical->setToolTip(ui_->actionAlphabetical->text());
    auto* order = new QActionGroup(this); order->addAction(ui_->actionCategorized); order->addAction(ui_->actionAlphabetical);
    auto* values = new QActionGroup(this);
    for (auto* action : {ui_->actionProperties, ui_->actionInheritance, ui_->actionDefaultProperties, ui_->actionDefaultInheritance}) {
        values->addAction(action); action->setCheckable(true); action->setToolTip(action->text());
    }
    ui_->actionProperties->setEnabled(true); ui_->actionInheritance->setEnabled(true);
    connect(ui_->actionProperties, &QAction::triggered, this, [this] { setConfigMode(false, false); });
    connect(ui_->actionInheritance, &QAction::triggered, this, [this] { setConfigMode(false, true); });
    connect(ui_->actionDefaultProperties, &QAction::triggered, this, [this] { setConfigMode(true, false); });
    connect(ui_->actionDefaultInheritance, &QAction::triggered, this, [this] { setConfigMode(true, true); });
    auto* icons = new QMenu(this); icons->setObjectName("connectionIconMenu");
    ui_->actionConnectionIcon->setMenu(icons); ui_->actionConnectionIcon->setToolTip("Choose connection icon");
    connect(icons, &QMenu::aboutToShow, this, [this, icons] {
        editor_->flush(); icons->clear(); const ProfileReference owner{editorDocument_, editor_->id()}; const bool defaults = editor_->defaultsMode();
        for (const auto& option : ConnectionIcons::choices(editor_->icon())) {
            const auto entry = option.toMap(); const auto name = entry.value("value").toString();
            auto* action = icons->addAction(qvariant_cast<QIcon>(entry.value("icon")), entry.value("text").toString());
            action->setData(name); action->setCheckable(true); action->setChecked(name == editor_->icon());
            connect(action, &QAction::triggered, this, [this, owner, name, defaults] {
                guard([this, owner, name, defaults] {
                    if (defaults) { if (editor_->defaultsMode()) editor_->setIcon(name); }
                    else if (!editor_->defaultsMode() && selectConnectionProfile(owner)) editor_->setIcon(name);
                });
            });
        }
    });
    if (auto* button = qobject_cast<QToolButton*>(ui_->configToolbar->widgetForAction(ui_->actionConnectionIcon))) button->setPopupMode(QToolButton::InstantPopup);
    connect(ui_->actionTabFullscreen, &QAction::triggered, this, [this] {
        fullscreenPane(currentPane());
    });
    connect(ui_->actionTabMinimize, &QAction::triggered, this, [this] { if (auto* pane = currentPane()) pane->window()->showMinimized(); });
    // Sessions are dock tabs: track the one in use and keep the General placeholder current.
    connect(ui_->dockManager, &ads::CDockManager::focusedDockWidgetChanged, this, [this](ads::CDockWidget*, ads::CDockWidget* now) {
        if (isSessionDock(now) && now->dockManager() == ui_->dockManager) { lastSession_ = now; updateActions(); }
    });
    connect(ui_->dockManager, &ads::CDockManager::floatingWidgetCreated, this, [this](ads::CFloatingDockContainer* floating) {
        floating->installEventFilter(this); sessionLayoutChanged();
    });
    connect(ui_->dockManager, &ads::CDockManager::dockAreaCreated, this, [this](ads::CDockAreaWidget* area) {
        connect(area, &ads::CDockAreaWidget::currentChanged, this, [this, area] {
            if (auto* dock = area->currentDockWidget(); isSessionDock(dock) && dock->dockManager() == ui_->dockManager && lastSession_ && lastSession_->dockAreaWidget() == area) lastSession_ = dock;
            updateActions();
        });
        sessionLayoutChanged();
    });
    connect(ui_->dockManager, &ads::CDockManager::dockWidgetAdded, this, &MainWindow::sessionLayoutChanged);
    connect(ui_->dockManager, &ads::CDockManager::dockWidgetRemoved, this, &MainWindow::sessionLayoutChanged);
    connect(ui_->dockManager, &ads::CDockContainerWidget::dockAreasAdded, this, &MainWindow::sessionLayoutChanged);
    connect(ui_->dockManager, &ads::CDockContainerWidget::dockAreasRemoved, this, &MainWindow::sessionLayoutChanged);
    connect(ui_->generalPanel(), &ads::CDockAreaWidget::currentChanged, this, &MainWindow::updateActions);
    configureMenus();
    connect(ui_->connectionTree, &ConnectionTree::dragStarting, editor_, &ProfileEditor::flush);
    connect(ui_->connectionTree, &QTreeWidget::currentItemChanged, this, &MainWindow::selectionChanged);
    // Double-click opens a connection; on a folder it only expands/collapses.
    // Folders connect their contents only through the context-menu Connect.
    connect(ui_->connectionTree, &QTreeWidget::itemDoubleClicked, this, [this] {
        if (profiles_.value(selectedId()).value("kind") == "connection" && ui_->actionTreeConnect->isEnabled()) connectSelected(false);
    });
    connect(ui_->actionExpandAll, &QAction::triggered, ui_->connectionTree, &QTreeWidget::expandAll);
    connect(ui_->actionCollapseAll, &QAction::triggered, ui_->connectionTree, &QTreeWidget::collapseAll);
    connect(ui_->actionSort, &QAction::triggered, this, [this] { sortConnections(Qt::AscendingOrder); });
    connect(ui_->searchEdit, &QLineEdit::textChanged, this, &MainWindow::filterConnections);
    auto bindDock = [](ads::CDockWidget* dock, QAction* action) {
        connect(action, &QAction::toggled, dock, [dock](bool visible) { if (visible == dock->isClosed()) dock->toggleView(visible); });
        connect(dock, &ads::CDockWidget::viewToggled, action, [action](bool open) { const QSignalBlocker blocker(action); action->setChecked(open); });
    };
    bindDock(ui_->connectionsDock, ui_->actionViewConnections); bindDock(ui_->configDock, ui_->actionViewConfig);
    bindDock(ui_->notificationsDock, ui_->actionViewNotifications);
    auto bindToolbar = [this](QToolBar* toolbar, QAction* action) {
        connect(action, &QAction::toggled, toolbar, [toolbar](bool visible) { setShellVisible(toolbar, visible); });
        connect(toolbar, &QToolBar::visibilityChanged, action, [toolbar, action] {
            if (toolbar->property("presentationSuppressed").toBool()) return;
            const QSignalBlocker blocker(action); action->setChecked(!toolbar->isHidden());
        });
    };
    bindToolbar(ui_->quickConnectToolbar, ui_->actionViewQuickConnect); bindToolbar(ui_->externalToolsToolbar, ui_->actionViewExternalTools);
    bindToolbar(ui_->multiSshToolbar, ui_->actionViewMultiSsh);
    ui_->externalToolsToolbar->hide(); ui_->multiSshToolbar->hide();
    ui_->configHelpTitle->setText("Profile settings");
    ui_->configHelpText->setText("Enter or leaving the cell saves it. Escape cancels the cell. Passwords belong to the selected XML file.");
    ui_->configSplitter->setSizes({170, 65}); ui_->notificationSplitter->setSizes({226, 899});
#ifdef Q_OS_MACOS
    if (QGuiApplication::platformName() == "cocoa") { placeQuickConnectInTitleBar(); rmNativeActivateFullscreenDirectly(); }
#endif
    resetLayout(); updateSessionLayout();
    pollTimer_ = new QTimer(this);
    connect(pollTimer_, &QTimer::timeout, this, [this] {
        auto poll = [this](rm::Core& core, DocumentId document) {
            const auto events = core.poll_events();
            for (const auto& event : events) for (auto* pane : sessionPages()) {
                if (pane->document() != document || pane->id() != qstr(event.id)) continue;
                QPointer<SessionPane> guarded = pane;
                const QString kind = qstr(event.kind), text = qstr(event.text);
                QMetaObject::invokeMethod(pane, [guarded,kind,text] { if (guarded) guarded->event(kind,text); }, Qt::QueuedConnection);
            }
        };
        poll(*core_, {});
        for (const auto& doc : documents_) poll(doc->core(), doc->id());
    });
    initializeFiles();
    pollTimer_->start(16);
    // "Match System" follows the OS; Appearance swaps the palette, icons follow here.
    connect(QGuiApplication::styleHints(), &QStyleHints::colorSchemeChanged, this, [] { ThemeIcons::restyle(); });
    preferences_ = new ApplicationPreferences(preferencesPath, this);
    vncTrust_ = std::make_unique<VncTrustStore>(preferencesPath.isEmpty() ? QString() : QFileInfo(preferencesPath).absoluteDir().filePath("vnc-certificates.json"));
    if (const auto loaded = vncTrust_->load(); !loaded.ok) notification(loaded.error, Notice::Warning);
    if (!preferencesPath.isEmpty()) {
        openFiles_ = new OpenFileList(QFileInfo(preferencesPath).absoluteDir().filePath("open-files.json"), this);
        openFiles_->load([this](QStringList paths, QStringList deleted) { restoreOpenFiles(paths, deleted); });
    }
    // Only the real application downloads Cisco's decoder, beside its preferences.
    if (!testMode_ && !preferencesPath.isEmpty()) openh264_ = new OpenH264Codec(QFileInfo(preferencesPath).absolutePath(), this);
    ui_->actionOptions->setShortcut(preferencesShortcut());
    connect(ui_->actionOptions, &QAction::triggered, this, &MainWindow::showOptions);
    preferences_->load([this, preferencesPath](PreferenceReply reply) {
        if (closeApproved_) return;
        preferencesReady_ = reply.result.ok && !preferencesPath.isEmpty();
        if (reply.result.ok) applyPreferences(reply.values); else { fail(reply.result.error); applyThemeStyle(); updateActions(); }
        ui_->actionOptions->setEnabled(true); ui_->actionOptions->setToolTip("Settings");
    });
}
void MainWindow::setConfigMode(bool defaults, bool inheritance) {
    if (defaults ? !preferencesReady_ || !documentRootSelected() : inheritance && !inheritanceAvailable()) return;
    guard([this, defaults, inheritance] {
        if (editor_->defaultsMode() == defaults) editor_->setInheritance(inheritance);
        else if (defaults) editor_->loadDefaults(defaults_, inheritance);
        else {
            editor_->load({}, {}); editor_->setInheritance(inheritance); properties();
        }
        updateActions();
    });
}
// Connections inherit Clipboard up to Settings unless they or a folder set it.
void MainWindow::applyClipboardDefault() {
    const bool value = defaults_.effective().value("clipboard").toBool();
    if (value == clipboardDefault_) return;
    clipboardDefault_ = value; core_->set_clipboard_default(value);
    for (const auto& doc : documents_) doc->setClipboardDefault(value);
    rebuildFiles();
}
void MainWindow::applyPreferences(PreferenceValues values) {
    defaults_ = values.defaults; applyClipboardDefault();
    openh264Enabled_ = values.openh264;
    if (openh264_) openh264_->setEnabled(values.openh264);
    editor_->setCategorized(values.categorized); ui_->actionShowHelp->setChecked(values.propertyHelp);
    ui_->actionViewQuickConnect->setChecked(values.quickConnect); ui_->actionLockToolbars->setChecked(values.lockToolbars);
    commandAsControl_ = values.commandAsControl; DesktopView::setCommandAsControl(values.commandAsControl);
    remoteCopy_ = values.remoteCopy;
    for (auto* pane : sessionPages()) if (auto* view = pane->findChild<TerminalView*>()) view->setRemoteCopyAllowed(remoteCopy_);
    // Updates are scheduled only once the stored choice is known, so an opt-out never races the default.
    autoUpdate_ = values.autoUpdate; updatePreferenceKnown_ = true; if (updater_) updater_->setAutomatic(values.autoUpdate);
    theme_ = values.theme; style_ = values.style; currentLook() = style_; applyTheme(*qApp, theme_); applyThemeStyle();
    updateActions();
}
PreferenceValues MainWindow::currentPreferences() const {
    PreferenceValues values;
    values.categorized = editor_->categorized(); values.propertyHelp = ui_->actionShowHelp->isChecked();
    values.quickConnect = ui_->actionViewQuickConnect->isChecked(); values.lockToolbars = ui_->actionLockToolbars->isChecked();
    values.defaults = defaults_; values.openh264 = openh264Enabled_;
    values.commandAsControl = commandAsControl_; values.autoUpdate = autoUpdate_; values.theme = theme_; values.style = style_;
    values.remoteCopy = remoteCopy_;
    return values;
}
void MainWindow::applyThemeStyle() {
    ui_->connectionTree->setSelectionBehavior(lookIsModern() ? QAbstractItemView::SelectItems : QAbstractItemView::SelectRows);
    ui_->connectionTree->setMouseTracking(lookIsModern());
    if (appliedLook_ != currentLook()) {
        appliedLook_ = currentLook(); treeGenerations_.clear(); rebuildFiles();
    }
    ThemeIcons::restyle();
}
void MainWindow::showOptions() { guard([this] { openSettings(0); }); }
void MainWindow::openSettings(int page) {
    if (!optionsDialog_) {
        auto* dialog = new OptionsDialog(currentPreferences(), preferences_, this, openh264_, terminalAppearance_, vncTrust_.get()); optionsDialog_ = dialog;
        connect(dialog, &OptionsDialog::applied, this, &MainWindow::applyPreferences);
        connect(dialog, &OptionsDialog::themePreviewed, this, [](const QString& theme) { applyTheme(*qApp, theme); ThemeIcons::restyle(); });
        dialog->open();
    }
    if (page) qobject_cast<OptionsDialog*>(optionsDialog_.data())->showPage(page);
    optionsDialog_->raise(); optionsDialog_->activateWindow();
}
MainWindow::~MainWindow() {
    // Child widgets can emit focus/editor signals during QMainWindow teardown.
    closeApproved_ = true; closeRequested_ = false; cancelCredentials();
    for (auto* child : findChildren<QObject*>()) child->disconnect(this);
    QList<QPointer<QWidget>> windows = retiredWindows_;
    for (const auto& window : ownedFullscreen_) windows.append(window.data());
    // Sessions first: their views must be destroyed while the windows' GPU contexts exist.
    closeAllSessions(); for (const auto& window : windows) delete window.data(); delete files_; files_ = nullptr; documents_.clear();
}
void MainWindow::changeEvent(QEvent* event) {
    QMainWindow::changeEvent(event);
    if (event->type() == QEvent::WindowStateChange && ui_) {
        const QSignalBlocker blocker(ui_->actionFullscreen); ui_->actionFullscreen->setChecked(isFullScreen());
        fitTitleBar();
    }
}
void MainWindow::closeEvent(QCloseEvent* event) {
    if (keepRunning_ && !quitting_ && !closeApproved_) { event->ignore(); hideToBackground(); return; }
    if (!closeApproved_) editor_->flush();
    if (!closeApproved_ && (autoSaveQueued_ || autoSaveInFlight_ || editor_->dirty())) {
        // A close the guard drops or the user cancels (e.g. save recovery) also cancels Restart & Update.
        QPointer<MainWindow> self(this);
        auto attempt = std::shared_ptr<bool>(new bool(false), [self](bool* closed) {
            if (!*closed && self && !self->closeApproved_) self->relaunchAfterUpdate_ = false;
            delete closed;
        });
        event->ignore(); guard([this, attempt] { *attempt = true; quit(); }); return;
    }
    if (!closeApproved_) for (const auto& doc : documents_) {
        if (doc->status().busy || !doc->status().warning.isEmpty() || doc->pending()) { closeRequested_ = true; event->ignore(); return; }
    }
    if (!closeApproved_ && transitionPending_) {
        closeRequested_ = true; event->ignore(); return;
    }
    // Before anything irreversible: the helper must be ready, or the user chooses to quit without updating.
    if (!closeApproved_ && updater_ && !skipUpdateOnExit_ && updater_->installOnExit() && !updater_->prepared()) {
        if (!updater_->preparing()) { showUpdateProgress(); updater_->prepare(); }
        event->ignore(); return;
    }
    closeApproved_ = true; cancelCredentials();
    closeAllSessions();
    if (sshTrust_ && !sshTrustStopped_) {
        sshTrust_->shutdown([this] { sshTrustStopped_ = true; finishSshShutdown(); });
    }
    if (terminalAppearance_ && !appearanceStopped_) {
        if (optionsDialog_) { optionsDialog_->hide(); optionsDialog_->deleteLater(); }
        terminalAppearance_->shutdown([this] { appearanceStopped_ = true; finishSshShutdown(); });
    }
    if (!sshWorkers_.isEmpty() || !vncWorkers_.isEmpty() || VncWorker::activeWorkers() != 0 || !sshTrustStopped_ || !appearanceStopped_) { event->ignore(); return; }
    if (files_) for (auto id : documentOrder_) files_->lock(id);
    if (updater_ && !skipUpdateOnExit_ && updater_->prepared() && updater_->installOnExit()) {
        QString error;
        if (!updater_->commit(relaunchAfterUpdate_, &error)) notification("Update not installed: " + error);
    }
    event->accept();
    // Closing the last window no longer ends the app. Not QApplication::quit(): that comes back as a quit request.
    if (keepRunning_) QTimer::singleShot(0, qApp, [] { QCoreApplication::exit(0); });
}
namespace {
// Application events a window kept in the background must handle itself.
class BackgroundEvents final : public QObject {
public:
    explicit BackgroundEvents(MainWindow* window) : QObject(window), window_(window) { qApp->installEventFilter(this); }
protected:
    bool eventFilter(QObject* watched, QEvent* event) override {
        // Dock > Quit and logging out. Qt would skip the hidden window, and with it saving and session shutdown.
        if (watched == qApp && event->type() == QEvent::Quit) { event->ignore(); window_->quit(); return true; }
        // A sheet needs its window, e.g. Options or an unsaved change while quitting.
        if (event->type() == QEvent::Show && window_->isHidden())
            if (auto* dialog = qobject_cast<QDialog*>(watched); dialog && dialog->windowModality() == Qt::WindowModal &&
                dialog->parentWidget() && dialog->parentWidget()->window() == window_) window_->showFromBackground();
        return QObject::eventFilter(watched, event);
    }
private:
    MainWindow* window_;
};
}
void MainWindow::keepRunningWhenClosed() {
    if (keepRunning_) return;
    keepRunning_ = true; QApplication::setQuitOnLastWindowClosed(false); new BackgroundEvents(this);
}
void MainWindow::hideToBackground() {
    editor_->flush();
    [[maybe_unused]] const bool fullscreen = isFullScreen();
    if (fullscreen) ui_->actionFullscreen->setChecked(false);
#ifdef Q_OS_MACOS
    if (QGuiApplication::platformName() == "cocoa") {
        rmNativeOnReopen([self = QPointer<MainWindow>(this)] { return self && !self->closeApproved_ && self->showFromBackground(); });
        rmNativeHideOnThisSpace(this);
        if (fullscreen) rmNativeKeepHiddenAfterFullScreen(this);
        return;
    }
#endif
    hide();
}
bool MainWindow::showFromBackground() {
    if (!isHidden()) return false;
    show(); raise(); return true;
}
void MainWindow::quit() {
    // Only this attempt: a quit the user cancels leaves the close button hiding the window.
    const QScopedValueRollback attempt(quitting_, true);
    close();
}
void MainWindow::finishSshShutdown() {
    if (closeApproved_ && sshWorkers_.isEmpty() && vncWorkers_.isEmpty() && VncWorker::activeWorkers() == 0 && sshTrustStopped_ && appearanceStopped_) QTimer::singleShot(0, this, [this] { quit(); });
}
void MainWindow::showTerminalAppearance() {
    if (closeApproved_) return;
    if (!terminalAppearance_) { fail("Terminal appearance storage path is unavailable."); return; }
    openSettings(OptionsDialog::TerminalPage);
}
void MainWindow::finishTransition() {
    transitionPending_ = false; updateActions();
    if (closeRequested_ && !autoSaveInFlight_ && !closeApproved_) {
        closeRequested_ = false; QTimer::singleShot(0, this, [this] { quit(); });
    }
}
void MainWindow::guard(std::function<void()> next) {
    if (closeApproved_ || ((transitionPending_) && !autoSaveInFlight_)) return;
    editor_->flush();
    if (autoSaveInFlight_ || autoSaveQueued_) {
        if (!pendingTransition_) pendingTransition_ = std::move(next);
        return;
    }
    if (!editor_->dirty()) { next(); return; }
    if (autoSaveError_) { recoverSave(std::move(next)); return; }
    pendingTransition_ = std::move(next); queueAutoSave();
}
void MainWindow::queueAutoSave() {
    if (closeApproved_ || !editor_->dirty() || autoSaveInFlight_) return;
    autoSaveError_ = false;
    const auto committed = profiles_.value(editor_->id()), draft = editor_->draft();
    if (!editor_->defaultsMode() && credentialAttempt_ && credentialAttempt_->document == editorDocument_ && (draft.value("overrides") != committed.value("overrides") || draft.value("parent") != committed.value("parent"))) {
        QString ancestor = credentialAttempt_->profile;
        while (!ancestor.isEmpty()) {
            if (ancestor == editor_->id()) { cancelCredentials(); break; }
            ancestor = profiles_.value(ancestor).value("parent").toString();
        }
    }
    if (autoSaveQueued_) return;
    autoSaveQueued_ = true;
    // Delegate commit/close and any initiating command must finish first.
    QTimer::singleShot(0, this, &MainWindow::startAutoSave);
}
void MainWindow::startAutoSave() {
    if (!autoSaveQueued_ || autoSaveInFlight_ || closeApproved_) return;
    if (transitionPending_ || (!editor_->defaultsMode() && context(editorDocument_) && context(editorDocument_)->status().busy)) return;
    autoSaveQueued_ = false;
    if (!editor_->dirty()) { autoSaveFinished(false); return; }
    autoSaveInFlight_ = true; statusBar()->showMessage("Saving…");
    saveDraft({});
}
void MainWindow::autoSaveFailed(const QString& error) {
    autoSaveQueued_ = false; autoSaveInFlight_ = false; autoSaveError_ = true;
    pendingTransition_ = {}; closeRequested_ = false; finishTransition();
    fail(error.isEmpty() ? "Save canceled. The pending value has not been saved." : error);
}
void MainWindow::autoSaveFinished(bool canceled) {
    autoSaveInFlight_ = false; autoSaveQueued_ = false; autoSaveError_ = false;
    auto next = std::move(pendingTransition_); pendingTransition_ = {};
    if (!editor_->dirty()) {
        properties();
        if (!canceled) statusBar()->showMessage(editor_->defaultsMode() ? "Connection defaults saved" : "Connection XML saved", 3000);
    }
    if (canceled) { closeRequested_ = false; next = {}; }
    updateActions(); if (next && !closeApproved_) next();
}
void MainWindow::recoverSave(std::function<void()> next) {
    if (saveRecovery_) { saveRecovery_->raise(); return; }
    transitionPending_ = true; updateActions();
    auto* dialog = new QMessageBox(QMessageBox::Warning, editor_->defaultsMode() ? "Defaults not saved" : "Connection not saved", "The pending value could not be saved. Retry, revert to the saved value, or stay here?",
                                  QMessageBox::Retry | QMessageBox::Discard | QMessageBox::Cancel, this);
    dialog->setObjectName("saveRecovery"); dialog->setTextFormat(Qt::PlainText); dialog->button(QMessageBox::Discard)->setText("Revert");
    dialog->setDefaultButton(QMessageBox::Cancel); dialog->setEscapeButton(QMessageBox::Cancel);
    dialog->setWindowModality(Qt::WindowModal); dialog->setAttribute(Qt::WA_DeleteOnClose); saveRecovery_ = dialog;
    connect(dialog, &QDialog::finished, this, [this, next = std::move(next)](int answer) mutable {
        saveRecovery_.clear(); finishTransition();
        if (answer == QMessageBox::Retry) { pendingTransition_ = std::move(next); queueAutoSave(); }
        else if (answer == QMessageBox::Discard) { autoSaveError_ = false; revertEditor(); if (next) next(); }
    }); dialog->open();
}
void MainWindow::selectTree(const QString& id, bool document) {
    const QSignalBlocker blocker(ui_->connectionTree);
    for (QTreeWidgetItemIterator it(ui_->connectionTree); *it; ++it) {
        const auto value = (*it)->data(0, Qt::UserRole);
        if ((document && (*it)->type() == DocumentItem && value.value<DocumentRootReference>().document == editorDocument_) ||
            (!document && (*it)->type() == ProfileItem && value.value<ProfileReference>() == ProfileReference{editorDocument_, id})) { ui_->connectionTree->setCurrentItem(*it); return; }
    }
}
void MainWindow::selectionChanged() {
    if (editor_->defaultsMode()) {
        // Defaults belong to the connections file; selecting anything else returns to Properties.
        if (documentRootSelected() || !ui_->connectionTree->currentItem()) { syncSelectedFile(); updateActions(); return; }
        setConfigMode(false, false); return;
    }
    const auto target = selectedId(); const bool document = documentRootSelected();
    const bool empty = !ui_->connectionTree->currentItem();
    const auto owner = selectedDocument();
    if (owner == editorDocument_ && target == editor_->id() && document == editor_->documentRoot()) return;
    if (!editorDocument_.valid()) { properties(); return; }
    selectTree(editor_->id(), editor_->documentRoot());
    guard([this, owner, target, document, empty] {
        if (empty) { const QSignalBlocker blocker(ui_->connectionTree); ui_->connectionTree->setCurrentItem(nullptr); properties(); }
        else if (document) selectConnectionFile(owner);
        else selectConnectionProfile({owner, target});
    });
}
void MainWindow::previewDraft() {
    if (!editor_->id().isEmpty()) {
        try {
            const auto effective = activeCore().preview_profile(bytes(QString::fromUtf8(QJsonDocument(editor_->draft()).toJson(QJsonDocument::Compact))));
            editor_->preview(QJsonDocument::fromJson(qstr(effective).toUtf8()).object());
        } catch (const rust::Error&) { editor_->invalid(); }
    }
    updateActions();
}
QString MainWindow::selectedId() const {
    auto* item = ui_->connectionTree->currentItem();
    if (!item || item->type() != ProfileItem) return {};
    return item->data(0, Qt::UserRole).value<ProfileReference>().profile;
}
bool MainWindow::documentRootSelected() const {
    auto* item = ui_->connectionTree->currentItem(); return item && item->type() == DocumentItem;
}
// Only items inside a folder have something to inherit from.
bool MainWindow::inheritanceAvailable() const {
    const auto doc = context(selectedDocument()); const auto id = selectedId();
    return doc && !id.isEmpty() && !doc->profiles().value(id).value("parent").toString().isEmpty();
}
void MainWindow::fail(const QString& message) {
    lastError_ = message; statusBar()->showMessage(message); notification(message, Notice::Error);
    if (!testMode_) {
        auto* dialog = new QMessageBox(QMessageBox::Warning, "CMRemote", message, QMessageBox::Ok, this);
        dialog->setTextFormat(Qt::PlainText); dialog->setAttribute(Qt::WA_DeleteOnClose); dialog->open();
    }
}
void MainWindow::rebuild(const QString& selected) {
    rebuildFiles(); if (!selected.isEmpty()) selectConnectionProfile({editorDocument_, selected});
}
void MainWindow::properties() {
    if (editor_->defaultsMode()) {
        if (documentRootSelected() || !ui_->connectionTree->currentItem()) { syncSelectedFile(); updateActions(); return; }
        editor_->load({}, {}); editor_->setInheritance(false); // a connection or folder was selected
    }
    const bool sameDocument = editorDocument_ == selectedDocument();
    const bool root = documentRootSelected(); const auto id = selectedId();
    const bool same = sameDocument && editor_->documentRoot() == root && (root || editor_->id() == id);
    if (same && (editor_->dirty() || editor_->editing())) { updateActions(); return; }
    syncSelectedFile();
    if (root) {
        const auto doc = context(editorDocument_);
        if (doc) editor_->loadDocument(doc->status().passwordProtected, doc->status().fullEncryption, documentHelp(), doc->canWrite());
        else editor_->loadDocument({}, false, documentHelp(), false);
    } else if (same) editor_->adopt(profiles_.value(id), profiles_);
    else editor_->load(profiles_.value(id), profiles_);
    if (editor_->inheritance() && !inheritanceAvailable()) editor_->setInheritance(false);
    updateActions();
}
void MainWindow::revertEditor() {
    if (editor_->defaultsMode()) { editor_->loadDefaults(defaults_, editor_->inheritance()); return; }
    pendingPassword_.reset(); editor_->finishPasswordEdit();
    if (editor_->documentRoot()) {
        const auto doc = context(editorDocument_);
        if (doc) editor_->loadDocument(doc->status().passwordProtected, doc->status().fullEncryption, documentHelp(), doc->canWrite());
        else editor_->loadDocument({}, false, documentHelp(), false);
    } else editor_->adopt(profiles_.value(editor_->id()), profiles_);
}
void MainWindow::updateActions() {
    const bool open = context(selectedDocument()) && context(selectedDocument())->status().metadataAvailable;
    const bool selected = open && !selectedId().isEmpty();
    const bool editable = open && !transitionPending_;
    ui_->actionCategorized->setChecked(editor_ && editor_->categorized()); ui_->actionAlphabetical->setChecked(editor_ && !editor_->categorized());
    const bool defaults = editor_ && editor_->defaultsMode();
    ui_->actionProperties->setChecked(!defaults && !editor_->inheritance()); ui_->actionInheritance->setChecked(!defaults && editor_->inheritance());
    ui_->actionDefaultProperties->setChecked(defaults && !editor_->inheritance()); ui_->actionDefaultInheritance->setChecked(defaults && editor_->inheritance());
    const bool defaultsAvailable = preferencesReady_ && !transitionPending_ && documentRootSelected();
    ui_->actionProperties->setEnabled(true); ui_->actionInheritance->setEnabled(!defaults && !transitionPending_ && inheritanceAvailable());
    ui_->actionDefaultProperties->setEnabled(defaultsAvailable); ui_->actionDefaultInheritance->setEnabled(defaultsAvailable);
    ui_->configGrid->setEnabled((defaults || selected || documentRootSelected()) && !transitionPending_ && !autoSaveInFlight_); ui_->connectionTree->setEnabled(!transitionPending_);
    ui_->actionAddFolder->setEnabled(editable); ui_->actionAddConnection->setEnabled(editable);
    ui_->actionTreeRename->setEnabled(selected && editable); ui_->actionTreeDelete->setEnabled(selected && editable);
    const auto profile = profiles_.value(selectedId()), effective = profile.value("effective").toObject();
    bool rdpAvailable = false;
#ifdef RM_WITH_RDP
    rdpAvailable = true;
#endif
    ui_->quickConnectButton->setEnabled(!transitionPending_ && (rdpAvailable || quickConnectProtocol() != "rdp"));
    ui_->actionTreeConnect->setEnabled(editable && !connectableProfiles(selectedDocument(), selectedId()).isEmpty());
    auto* current = currentPane();
    ui_->actionConnectionIcon->setEnabled((defaults || selected) && !transitionPending_ && !autoSaveInFlight_ && !editor_->inheritance());
    ui_->actionConnectionIcon->setIcon(ConnectionIcons::resolve(editor_->icon(), profile.value("kind") == "folder"));
    ui_->actionSaveAsConnection->setEnabled(current && current->profile().isEmpty() && editable);
    const bool tab = current != nullptr;
    ui_->actionTabFullscreen->setEnabled(tab && !transitionPending_);
    ui_->actionTabFullscreen->setToolTip(SessionFullscreenController::hasBar() ? "Show this session fullscreen in its window; exit using the connection bar"
        : "Show this session fullscreen in its window; exit using the window's title bar at the top of the screen");
    ui_->actionTabMinimize->setEnabled(tab); ui_->actionTabMinimize->setToolTip("Minimize the window; keep the session connected");
    ui_->actionTabDisconnect->setEnabled(tab && current->active() && !transitionPending_); ui_->actionTabReconnect->setEnabled(tab && !transitionPending_);
    ui_->actionNextSession->setEnabled(tab); ui_->actionPreviousSession->setEnabled(tab);
    ui_->actionAddPanel->setEnabled(tab && panelPanes(currentPanel()).size() > 1 && !transitionPending_);
    bool associated = false;
    for (auto* pane : sessionPages()) associated = associated || (pane->profile() == selectedId() && pane->document() == selectedDocument() && selected && pane->active());
    ui_->actionTreeDisconnect->setEnabled(associated && !transitionPending_);
    updateFileActions();
}
void MainWindow::sortConnections(Qt::SortOrder order) {
    editor_->flush(); treeOrder_ = order; ui_->connectionTree->sortItems(0, order);
}
void MainWindow::filterConnections() {
    const auto query = ui_->searchEdit->text().trimmed();
    for (QTreeWidgetItemIterator it(ui_->connectionTree); *it; ++it) (*it)->setHidden(false);
    if (query.isEmpty()) return;
    for (QTreeWidgetItemIterator it(ui_->connectionTree); *it; ++it) (*it)->setHidden((*it)->type() != DocumentItem);
    for (QTreeWidgetItemIterator it(ui_->connectionTree); *it; ++it) {
        auto* item = *it;
        QJsonObject profile;
        if (item->type() == ProfileItem) {
            const auto ref = item->data(0, Qt::UserRole).value<ProfileReference>();
            if (const auto doc = context(ref.document)) profile = doc->profiles().value(ref.profile);
        }
        const auto host = profile.value("effective").toObject().value("host").toString();
        if (!item->text(0).contains(query, Qt::CaseInsensitive) && !host.contains(query, Qt::CaseInsensitive)) continue;
        for (auto* ancestor = item; ancestor; ancestor = ancestor->parent()) ancestor->setHidden(false);
    }
}
void MainWindow::add(bool folder) {
    if (documentState_ != DocumentState::Open) return;
    const auto document = selectedDocument(); const auto id = selectedId(); const bool root = documentRootSelected();
    guard([this, folder, document, id, root] {
        if (!(root ? selectConnectionFile(document) : selectConnectionProfile({document, id}))) return;
        QString parent = selectedId(); if (profiles_.value(parent).value("kind") != "folder") parent = profiles_.value(parent).value("parent").toString();
        auto overrides = defaults_.overrides(); if (!folder) overrides["host"] = "";
        const QJsonObject request{{"name", folder ? "New folder" : "New connection"}, {"kind", folder ? "folder" : "connection"},
            {"parent", parent.isEmpty() ? QJsonValue(QJsonValue::Null) : QJsonValue(parent)}, {"overrides", overrides}};
        writeFileProfile(rm::ProfileChange::Create, QString::fromUtf8(QJsonDocument(request).toJson(QJsonDocument::Compact)), [this, document] {
            if (editorDocument_ == document && !editor_->defaultsMode()) editor_->focusName();
        }, !parent.isEmpty() && defaults_.inherits("password"));
    });
}
void MainWindow::addFolder() { add(true); }
void MainWindow::addConnection() { add(false); }
void MainWindow::saveDraft(std::function<void()> next) {
    if (editor_->defaultsMode()) {
        auto values = currentPreferences(); values.defaults = editor_->defaultsDraft();
        updateActions();
        preferences_->save(values, [this, next = std::move(next)](PreferenceReply reply) {
            if (!reply.result.ok) { autoSaveFailed(reply.result.error); return; }
            defaults_ = reply.values.defaults; editor_->acceptDefaults(); lastError_.clear(); applyClipboardDefault();
            notification("Connection defaults saved");
            autoSaveFinished(false);
            if (!reply.result.warning.isEmpty()) fail(reply.result.warning);
            if (next && !closeApproved_) next();
        });
        return;
    }
    if (editor_->documentRoot()) {
        const auto doc = context(editorDocument_); if (!doc) return;
        if (doc->status().passwordProtected != editor_->requestedProtection()) passwordProtectFile(editor_->requestedProtection());
        else protectFile(editor_->requestedFullEncryption());
        return;
    }
    if (editor_->passwordPending()) { savePasswordEdit(std::move(next)); return; }
    writeProfile(rm::ProfileChange::Update, QString::fromUtf8(QJsonDocument(editor_->draft()).toJson(QJsonDocument::Compact)), std::move(next));
}
void MainWindow::saveSelected() {
    if (transitionPending_ || (editor_->id().isEmpty() && !editor_->documentRoot() && !editor_->defaultsMode())) return;
    editor_->flush(); if (autoSaveError_) recoverSave({}); else queueAutoSave();
}
void MainWindow::connectSelected(bool mock) {
    const ProfileReference ref{selectedDocument(), selectedId()};
    guard([this, ref, mock] { if (selectConnectionProfile(ref)) connectCommitted(mock); });
}
void MainWindow::connectCommitted(bool mock) {
    const auto id = selectedId(); if (id.isEmpty()) return;
    if (profiles_.value(id).value("kind") == "folder") {
        const auto members = connectableProfiles(editorDocument_, id, mock);
        if (members.isEmpty()) { fail("This folder has no connections that can be opened."); return; }
        folderConnect_ = FolderConnect{editorDocument_, id, members, currentPanel(), mock};
        continueFolderConnect(); return;
    }
    // An open tab is shown; a disconnected one also reconnects (double-click or Connect).
    for (auto* pane : sessionPages())
        if (pane->profile() == id && pane->document() == editorDocument_) {
            focusPane(pane);
            if (pane->disconnected() && credentialPage_ != pane) reconnectPane(pane);
            return;
        }
    const auto effective = profiles_.value(id).value("effective").toObject();
    if (!mock && !supportedProtocol(effective.value("protocol").toString())) { fail("This protocol has no network backend."); return; }
    if (profiles_.value(id).value("kind") != "connection") { fail("Folders cannot open sessions"); return; }
    if (!effective.value("unsupported").toArray().isEmpty()) { fail("This native connection has unsupported settings; edit them before connecting."); return; }
    requestSession(id, sessionTarget(effective), mock, currentPanel(), nullptr, false, editorDocument_);
}
QStringList MainWindow::connectableProfiles(DocumentId document, const QString& id, bool mock) const {
    const auto doc = context(document); if (!doc) return {};
    bool rdp = mock;
#ifdef RM_WITH_RDP
    rdp = true;
#endif
    const auto connectable = [&](const QJsonObject& profile) {
        const auto effective = profile.value("effective").toObject(); const auto protocol = effective.value("protocol").toString();
        return profile.value("kind") == "connection" && supportedProtocol(protocol) && (rdp || protocol != "rdp") &&
            effective.value("unsupported").toArray().isEmpty() && !effective.value("host").toString().isEmpty();
    };
    const auto profile = doc->profiles().value(id);
    if (profile.value("kind") != "folder") return connectable(profile) ? QStringList{id} : QStringList{};
    QSet<QString> inside{id}; QStringList result;
    // File order lists parents before children, so one pass collects the subtree.
    for (const auto& candidate : doc->order()) {
        const auto node = doc->profiles().value(candidate);
        if (!inside.contains(node.value("parent").toString())) continue;
        inside.insert(candidate); if (connectable(node)) result.append(candidate);
    }
    return result;
}
void MainWindow::continueFolderConnect() {
    // One credential attempt runs at a time; each finish or cancel resumes here.
    while (folderConnect_ && !closeApproved_ && !credentialDialog_ && !credentialAttempt_) {
        auto& run = *folderConnect_; const auto doc = context(run.document);
        if (!doc || run.pending.isEmpty()) { folderConnect_.reset(); return; }
        const auto id = run.pending.takeFirst(); bool open = false;
        for (auto* pane : sessionPages()) open = open || (pane->profile() == id && pane->document() == run.document);
        if (open) continue;
        const auto target = attemptTarget(*doc, id, run.folder); if (!target) continue;
        requestSession(id, *target, run.mock, run.owner, nullptr, false, run.document, run.folder);
    }
}
void MainWindow::quickConnect(const QString& endpoint, bool mock) {
    const auto protocol = quickConnectProtocol();
    guard([this, endpoint, mock, protocol] {
        const auto target = protocol == "vnc" ? parseVncTarget(endpoint) : protocol == "ssh" ? parseSshTarget(endpoint) :
            protocol == "sftp" ? parseSftpTarget(endpoint) : protocol == "ftp" ? parseFtpTarget(endpoint) :
            protocol == "winrm" ? parseWinrmTarget(endpoint) : protocol == "telnet" ? parseTelnetTarget(endpoint) :
            protocol == "raw" ? parseRawTarget(endpoint) : protocol == "serial" ? parseSerialTarget(endpoint) : parseRdpTarget(endpoint);
        if (!target && protocol == "serial") { fail("Enter the name of a serial port, such as " + exampleSerialPort() + ", and its speed if it is not 9600."); return; }
        if (!target) { fail("Invalid target; use hostname, IPv4 or IPv6 with an optional port"); return; }
        const auto address = endpoint.trimmed();
        auto* history = ui_->quickConnectCombo;
        if (history->findText(address) < 0) history->addItem(address);
        while (history->count() > 20) history->removeItem(0);
        history->setCurrentText(address);
        requestSession({}, *target, mock, currentPanel());
    });
}
QString MainWindow::quickConnectProtocol() const { return ui_->quickConnectButton->property("protocol").toString(); }
void MainWindow::setQuickConnectProtocol(const QString& protocol) {
    for (auto* action : ui_->quickConnectButton->menu()->actions()) if (action->isEnabled() && action->data().toString() == protocol) {
        const auto previous = quickConnectProtocol();
        if (!previous.isEmpty() && previous != protocol) {
            const auto text = ui_->quickConnectCombo->currentText(), moved = followDefaultPort(text, previous, protocol);
            if (moved != text) ui_->quickConnectCombo->setCurrentText(moved);
        }
        action->setChecked(true); ui_->quickConnectButton->setText(action->text());
        ui_->quickConnectCombo->lineEdit()->setPlaceholderText(protocol == "serial" ? "Port, such as " + exampleSerialPort() : QString("Hostname or IP"));
        ui_->quickConnectButton->setProperty("protocol", protocol); updateActions(); return;
    }
}
void MainWindow::rebuildConnectionsMenu(QMenu* menu) {
    menu->clear();
    for (auto id : documentOrder_) {
        const auto doc = context(id); if (!doc) continue;
        const auto title = "Connections — " + QFileInfo(doc->status().path).fileName();
        if (!doc->status().metadataAvailable) { menu->addAction(ConnectionIcons::root(), title + " (locked)")->setEnabled(false); continue; }
        std::function<void(QMenu*, const QString&)> fill = [&](QMenu* parent, const QString& folder) {
            for (const auto& profile : doc->order()) {
                const auto node = doc->profiles().value(profile);
                if (node.value("parent").toString() != folder) continue;
                const auto name = node.value("name").toString();
                if (node.value("kind") == "folder") {
                    bool children = false;
                    for (const auto& other : doc->order()) children = children || doc->profiles().value(other).value("parent").toString() == profile;
                    if (!children) { parent->addAction(ConnectionIcons::profile(node), name)->setEnabled(false); continue; }
                    auto* sub = parent->addMenu(ConnectionIcons::profile(node), name); fill(sub, profile);
                    continue;
                }
                auto* action = parent->addAction(ConnectionIcons::profile(node), name);
                action->setEnabled(!connectableProfiles(id, profile).isEmpty());
                connect(action, &QAction::triggered, this, [this, reference = ProfileReference{id, profile}] {
                    guard([this, reference] { if (selectConnectionProfile(reference)) connectCommitted(false); });
                });
            }
        };
        auto* root = menu->addMenu(ConnectionIcons::root(), title); fill(root, {});
        if (root->isEmpty()) root->addAction("(empty)")->setEnabled(false);
    }
    if (menu->isEmpty()) menu->addAction("No connection files open")->setEnabled(false);
}
void MainWindow::requestSession(const QString& profile, SessionTarget target, bool mock, Panel owner, SessionPane* replacement, bool promptOnly, DocumentId document, const QString& folder) {
    if (closeApproved_) return;
    if (credentialDialog_ || credentialAttempt_) {
        if (credentialDialog_) credentialDialog_->raise();
        return;
    }
#ifndef RM_WITH_RDP
    if (!mock && target.protocol == "rdp") { fail("FreeRDP is disabled in this build"); return; }
#endif
    if (!mock || profile.isEmpty()) {
        const auto normalized = normalizeSessionTarget(target); if (!normalized) { fail("Invalid session target"); return; } target = *normalized;
    }
    if (!profile.isEmpty() && !context(document)) return;
    if (mock) { attachSession(profile, target, mock, owner, replacement, std::nullopt, document); return; }
    const auto revision = [this, document] { const auto doc = context(document); return doc ? doc->status().revision : QByteArray(); };
    signInTunnel(document, profile, owner, replacement, [=, before = revision(), page = QPointer<SessionPane>(replacement)](TunnelHops hops) {
        // Signing in to a jump host can take the user a while.
        if (hops && ((replacement && (!page || !isOpenPane(page))) || closeApproved_)) return;
        if (hops && revision() != before) { fail("The connection file changed while signing in to the SSH tunnel. Connect again."); return; }
        // Telnet, RAW and Serial have no account: there is nothing to unlock or ask for.
        if (passwordlessProtocol(target.protocol)) attachSession(profile, target, false, owner, page, std::nullopt, document, {}, {}, std::move(hops));
        else beginFileCredentials(document, profile, target, owner, page, promptOnly, folder, std::move(hops));
    });
}
void MainWindow::trackSshWorker(SshWorker* worker) {
    sshWorkers_.insert(worker);
    connect(worker, &SshWorker::finished, this, [this, worker](quint64) { sshWorkers_.remove(worker); finishSshShutdown(); });
}
void MainWindow::attachSession(const QString& profile, SessionTarget target, bool mock, Panel owner,
                               QPointer<SessionPane> replacement, std::optional<TransientCredentials> credentials, DocumentId document,
                               std::optional<rust::Box<rm::ssh::Authentication>> sshAuthentication,
                               std::optional<VncAuthentication> vncAuthentication, TunnelHops hops) {
    // The new session takes the old one's place, in its panel or its fullscreen window.
    if (replacement) { if (!isOpenPane(replacement)) return; owner = panelOf(replacement); }
    // A panel that closed meanwhile opens the session where new sessions go.
    if (!owner || !owner->dockManager()) owner = currentPanel();
    if (closeApproved_ || !owner) return;
    if (!replacement) for (auto* existing : sessionPages()) {
        if ((!profile.isEmpty() && existing->profile() == profile && existing->document() == document) ||
            (profile.isEmpty() && existing->profile().isEmpty() && existing->target() == target)) { focusPane(existing); return; }
    }
    if (!mock && (sshProtocol(target.protocol) || hops)) {
        if ((sshProtocol(target.protocol) && !sshAuthentication) || sshHostKeyPath_.isEmpty()) { fail("SSH authentication or host-key cache path is unavailable."); return; }
        if (!sshTrust_) { sshTrust_ = new SshHostKeyService(sshHostKeyPath_, this); sshTrustStopped_ = false; }
    }
    if (!mock && (target.protocol == "winrm" || target.protocol == "ftp") && !sshAuthentication) { fail(protocolLabel(target.protocol) + " needs a password for this session."); return; }
    if (!mock && target.protocol == "vnc" && !vncAuthentication) { fail("Session-only VNC authentication is required."); return; }
    try {
        auto& core = sessionCore(document);
        auto info = profile.isEmpty() ? (target.protocol == "vnc" ? core.open_temporary_vnc_session(bridgeVncTarget(target), mock) :
            target.protocol == "winrm" ? core.open_temporary_winrm_session(bridgeWinrmTarget(target), mock) :
            target.protocol == "serial" ? core.open_temporary_serial_session(bridgeSerialTarget(target), mock) :
            telnetProtocol(target.protocol) ? core.open_temporary_telnet_session(bridgeTelnetTarget(target), mock) :
            target.protocol == "ftp" ? core.open_temporary_ftp_session(bridgeFtpTarget(target), mock) :
            sshProtocol(target.protocol) ? core.open_temporary_ssh_session(bridgeSshTarget(target), mock) : core.open_temporary_session(bridgeTarget(target), mock)) :
            replacement ? core.reopen_session(bytes(replacement->id()), mock) : core.open_session(bytes(profile), mock);
        info.host = bytes(target.host); info.port = target.port; info.username = bytes(target.username); info.domain = bytes(target.domain); info.options = bridgeOptions(target.options);
        info.ssh_auth = bytes(target.sshAuth); info.ssh_key_path = bytes(target.sshKeyPath); info.view_only = target.protocol == "vnc" && target.viewOnly; info.winrm_https = target.winrmHttps; info.local_echo = target.localEcho;
        info.serial_speed = quint32(target.serialSpeed); info.serial_format = bytes(target.serialFormat); info.serial_flow = bytes(target.serialFlow); info.ftp_security = bytes(target.ftpSecurity);
        if (target.protocol == "vnc") info.domain = std::string();
        int index = -1; QString caption = (mock ? "MOCK · " : protocolLabel(target.protocol) + " · ") + qstr(info.title);
        auto* previous = replacement ? dockOf(replacement) : nullptr;
        if (previous) { index = owner->dockWidgets().indexOf(previous); caption = previous->windowTitle(); }
        // Attach only after QRhiWidget has enabled its RHI configuration.
        auto* pane = new SessionPane(info, profile, nullptr, document, clipboardEndpoint_);
        pane->setProperty("sessionProtocol", qstr(info.protocol));
        if (auto* view = pane->findChild<TerminalView*>()) {
            if (terminalAppearance_) view->setAppearance(terminalAppearance_->current());
            view->setRemoteCopyAllowed(remoteCopy_);
            connect(view, &TerminalView::appearanceRequested, this, &MainWindow::showTerminalAppearance);
            // Quick Connect sessions can be saved from beside Copy/Paste.
            if (profile.isEmpty()) {
                auto* save = new QAction("Save as Connection…", pane); save->setObjectName("actionSessionSaveAsConnection");
                connect(save, &QAction::triggered, this, [this, target = QPointer<SessionPane>(pane)] {
                    if (target && target->profile().isEmpty()) guard([this, target] { saveTemporaryToFile(target); });
                });
                view->setContextActions({save});
            }
        }
        if (auto* files = pane->findChild<FileBrowser*>()) files->setNativeDialogs(!testMode_);
        // The session's tab is a dock of its own in the panel.
        pane->setWindowTitle(caption);
        auto* dock = createSessionDock(ui_->dockManager, pane, QString("sessionDock%1").arg(nextSessionDock_++));
        dock->setIcon(context(document) ? ConnectionIcons::profile(context(document)->profiles().value(profile)) : ConnectionIcons::profile(QJsonObject{{"effective", QJsonObject{{"protocol", pane->target().protocol}}}}));
        configureSessionDock(dock);
        // Outside macOS (DesktopView::prepareWindow) the first remote desktop makes Qt replace the
        // window with one for GPU drawing. The replacement is not active: without this the desktop
        // gets no keys and its clipboard sharing waits until the user clicks the window.
        auto* host = owner->window(); const bool active = host->isActiveWindow();
        owner->dockManager()->addDockWidgetTabToArea(dock, owner, index);
        if (active && !host->isActiveWindow()) host->activateWindow();
        if (previous) {
            // The new tab takes the old one's place before the old one closes, so its panel stays.
            replacement->shutdown(); sessionCore(replacement->document()).close_session(bytes(replacement->id()));
            if (lastSession_ == previous) lastSession_ = dock;
            auto* full = fullscreenWindowOf(replacement);
            if (auto* manager = previous->dockManager()) manager->removeDockWidget(previous);
            if (full) full->fullscreen()->retarget(pane);
            delete previous;
        }
        dock->setAsCurrentTab();
        if (newPanelOnOpen_.removeAll(ProfileReference{document, profile})) splitPane(pane, ads::RightDockWidgetArea);
        if (owner->dockManager() == ui_->dockManager && !lastSession_) lastSession_ = dock;
        updateSessionLayout();
        connect(pane, &SessionPane::input, this, [this, document](const QString& session, const QString& text) {
            try { sessionCore(document).mock_input(bytes(session), bytes(text)); } catch (const rust::Error&) {}
        });
        connect(pane, &SessionPane::resized, this, [this, document](const QString& session, QSize size) {
            try { sessionCore(document).mock_resize(bytes(session), size.width(), size.height()); } catch (const rust::Error&) {}
        });
        connect(pane, &SessionPane::terminalTitleChanged, this, [this, target = QPointer<SessionPane>(pane)](const QString& title) {
            // The tab keeps its own name; escaped so a remote title is never read as rich text.
            if (auto* dock = target ? dockOf(target) : nullptr) dock->setTabToolTip(title.isEmpty() ? QString() : "<qt>" + title.toHtmlEscaped() + "</qt>");
        });
        QPointer<SessionPane> guarded = pane;
        connect(pane, &SessionPane::notice, this, [this](const QString& text) { notification(text, Notice::Warning); });
        connect(pane, &SessionPane::fileTransferNotice, this, [this](const QString& text, bool success) {
            notification(text, success ? Notice::Info : Notice::Warning);
        });
        connect(pane, &SessionPane::state, this, [this, guarded, document](const QString& session, const QString& state) {
            if (!guarded || guarded->id() != session || !guarded->active()) return;
            if (state == "failed" || state == "disconnected") offerReconnect(guarded);
            if (guarded->mock()) return;
            try { sessionCore(document).session_state(bytes(session), bytes(state)); } catch (const rust::Error&) {}
            const auto detail = guarded->statusDetail().trimmed();
            notification(describeSession(guarded) + ": " + state + (detail.isEmpty() || state == "connected" ? QString() : " — " + detail),
                         state == "failed" ? Notice::Error : state == "disconnected" ? Notice::Warning : Notice::Info);
            updateActions();
        });
        if (!mock && (target.protocol == "rdp" || target.protocol == "winrm" || target.protocol == "ftp" || target.protocol == "vnc")) {
            // Re-read so certificates trusted in another window apply; a read error keeps the last good list.
            vncTrust_->load();
            connect(pane, &SessionPane::certificateTrusted, this, [this, label = protocolLabel(target.protocol)](const QString& host, quint16 port, const QByteArray& certificate) {
                const auto saved = vncTrust_->pin(host, port, certificate);
                if (!saved.ok) notification("The " + label + " server certificate is trusted for this session only. " + saved.error, Notice::Warning);
                else if (!saved.warning.isEmpty()) notification(saved.warning, Notice::Warning);
            });
        }
        auto start = [this, pane, profile, target, mock, credentials = std::move(credentials), sshAuthentication = std::move(sshAuthentication), vncAuthentication = std::move(vncAuthentication)]() mutable -> bool {
            if (!mock && (terminalProtocol(target.protocol) || fileProtocol(target.protocol))) {
                SshWorker* worker = nullptr;
                try {
                    worker = passwordlessProtocol(target.protocol) ? pane->startUnauthenticated() : target.protocol == "winrm" || target.protocol == "ftp" ? pane->startCertified(std::move(*sshAuthentication), {vncTrust_->authorityCertificates(), vncTrust_->pinned(target.host, target.port)}) :
                        pane->startSsh(std::move(*sshAuthentication), sshTrust_);
                } catch (const rust::Error& error) { closePane(pane); fail(QString::fromUtf8(error.what())); return false; }
                if (!worker) { closePane(pane); fail(protocolLabel(target.protocol) + " worker could not start."); return false; }
                trackSshWorker(worker);
            }
            if (!mock && target.protocol == "vnc") {
                VncWorker* worker = nullptr;
                // Saved connections inherit Clipboard up to Settings; Quick Connect uses Settings.
                const bool clipboard = profile.isEmpty() ? clipboardDefault_ : target.options.clipboard;
                VncWorker::Options options{vncTrust_->authorityCertificates(), vncTrust_->pinned(target.host, target.port), target.username};
                try { worker = pane->startVnc(std::move(*vncAuthentication), clipboard, std::move(options), target.smartSize); }
                catch (const std::exception&) { closePane(pane); fail("VNC worker could not start."); return false; }
                if (!worker) { closePane(pane); fail("VNC worker could not start."); return false; }
                vncWorkers_.insert(worker);
                connect(worker, &VncWorker::finished, this, [this, worker](quint64) { vncWorkers_.remove(worker); finishSshShutdown(); });
            }
#ifdef RM_WITH_RDP
            if (!mock && target.protocol == "rdp") pane->startRdp({target.host, target.username, QFileInfo(dataPath_).absolutePath() + "/freerdp",
                                       std::move(credentials->password), target.port, credentials->clipboard || target.options.clipboard, target.domain, target.options,
                                       {1024, 768}, {}, 1, {}, RdpGraphicsPolicy::Gfx, {}, vncTrust_->authorityCertificates(), vncTrust_->servers()});
#endif
            return true;
        };
        if (hops) {
            connect(pane, &SessionPane::tunnelWorkerStarted, this, &MainWindow::trackSshWorker);
            pane->startTunnel(std::move(hops), sshTrust_, [start = std::make_shared<decltype(start)>(std::move(start))] { (*start)(); });
        } else if (!start()) return;
        focusPane(pane); notification(mock ? "Opened mock session " + describeSession(pane) : "Opening " + describeSession(pane) + (replacement ? " (reconnect)" : ""));
        // Connect in full screen, or an RDP connection whose mRemoteNG resolution is Fullscreen.
        const bool requestedFullscreen = fullscreenOnOpen_.removeAll(ProfileReference{document, profile});
        if (!fullscreenWindowOf(pane) && (requestedFullscreen || (!mock && target.protocol == "rdp" && target.options.resolution == "fullscreen"))) fullscreenPane(pane);
        if (!reconnectQueue_.isEmpty()) QTimer::singleShot(0, this, [this] { continueReconnectAll(); });
        updateActions();
    } catch (const rust::Error& e) { fail(QString::fromUtf8(e.what())); }
}
void MainWindow::saveAsConnection() {
    QPointer<SessionPane> pane = currentPane();
    if (!pane || !pane->profile().isEmpty()) return;
    guard([this, pane] { saveTemporaryToFile(pane); });
}
void MainWindow::closeTab(int index) {
    const auto panes = panelPanes(currentPanel());
    if (index >= 0 && index < panes.size()) closePane(panes.at(index));
}
void MainWindow::disconnectPane(SessionPane* pane) {
    if (!pane) return;
    // Closing leaves fullscreen; a session that only disconnects stays and offers Reconnect.
    if (pane->property("closingPane").toBool()) exitFullscreenFor(pane);
    if (credentialPage_ == pane) cancelCredentials();
    if (pane->active() && !pane->mock()) notification("Disconnecting " + describeSession(pane));
    pane->shutdown();
    try { sessionCore(pane->document()).session_state(bytes(pane->id()), "disconnected"); } catch (const rust::Error&) {}
    offerReconnect(pane);
    updateActions();
}
void MainWindow::disconnectCurrent() {
    disconnectPane(currentPane());
}
void MainWindow::reconnectCurrent() {
    if (auto* pane = currentPane()) reconnectPane(pane);
}
void MainWindow::reconnectPane(QPointer<SessionPane> pane, bool promptOnly) {
    if (!pane) return;
    guard([this, pane, promptOnly] {
        if (!pane || !isOpenPane(pane)) return;
        disconnectPane(pane);
        auto reopen = [this, pane, promptOnly] {
            if (!pane || !isOpenPane(pane) || closeApproved_) return;
            const auto profile = pane->profile(); auto target = pane->target();
            if (!profile.isEmpty()) {
                const auto owningProfiles = context(pane->document()) ? context(pane->document())->profiles() : QHash<QString, QJsonObject>{};
                const auto effective = owningProfiles.value(profile).value("effective").toObject();
                if (!effective.value("unsupported").toArray().isEmpty()) { fail("This native connection has unsupported settings; edit them before reconnecting."); return; }
                if (!pane->mock() && !supportedProtocol(effective.value("protocol").toString())) { fail("This protocol has no network backend."); return; }
                target = sessionTarget(effective);
            }
            requestSession(profile, target, pane->mock(), panelOf(pane), pane, promptOnly, pane->document());
        };
        if (pane->vncRetiring()) pane->afterVncRetirement(std::move(reopen));
        else if (pane->sshRetiring()) pane->afterSshRetirement(std::move(reopen)); else reopen();
    });
}
void MainWindow::deleteSelected() {
    const ProfileReference ref{selectedDocument(), selectedId()};
    guard([this, ref] { if (selectConnectionProfile(ref)) deleteCommitted(); });
}
bool MainWindow::subtreeHasTab(const QString& id) const {
    for (auto* pane : sessionPages()) {
        if (pane->document() != editorDocument_) continue;
        QString ancestor = pane->profile();
        while (!ancestor.isEmpty()) {
            if (ancestor == id) return true;
            ancestor = profiles_.value(ancestor).value("parent").toString();
        }
    }
    return false;
}
void MainWindow::deleteCommitted() {
    const auto id = selectedId(); if (id.isEmpty()) return;
    if (subtreeHasTab(id)) { fail("Close all tabs in this profile subtree before deleting it"); return; }
    const auto document = editorDocument_;
    auto remove = [this, id, document] {
        if (!selectConnectionProfile({document, id})) return;
        if (subtreeHasTab(id)) { finishTransition(); fail("Close all tabs in this profile subtree before deleting it"); return; }
        writeProfile(rm::ProfileChange::Delete, id);
    };
    if (testMode_) { remove(); return; }
    transitionPending_ = true; updateActions();
    const auto profile = profiles_.value(id); const bool folder = profile.value("kind") == "folder";
    int inside = 0;
    std::function<void(const QTreeWidgetItem*)> count = [&](const QTreeWidgetItem* item) { for (int i = 0; i < item->childCount(); ++i) { ++inside; count(item->child(i)); } };
    if (auto* item = ui_->connectionTree->currentItem()) count(item);
    const auto name = "\u201C" + profile.value("name").toString() + "\u201D";
    const auto text = !folder ? "Delete the connection " + name + "?"
        : inside ? QString("Delete the folder %1 and the %2 item(s) inside it?").arg(name).arg(inside)
        : "Delete the empty folder " + name + "?";
    auto* dialog = new QMessageBox(QMessageBox::Question, folder ? "Delete folder" : "Delete connection", text, QMessageBox::Yes | QMessageBox::Cancel, this);
    dialog->setInformativeText("This cannot be undone.");
    dialog->button(QMessageBox::Yes)->setText("Delete");
    dialog->setObjectName("deleteProfile"); dialog->setTextFormat(Qt::PlainText); dialog->setDefaultButton(QMessageBox::Cancel);
    dialog->setWindowModality(Qt::WindowModal); dialog->setAttribute(Qt::WA_DeleteOnClose);
    connect(dialog, &QDialog::finished, this, [this, remove](int answer) { if (answer == QMessageBox::Yes) remove(); else finishTransition(); });
    dialog->open();
}

void MainWindow::setUpdateSource(const QUrl& source) { delete updateChecker_; updateChecker_ = new UpdateChecker(this, source); }
void MainWindow::checkForUpdates() {
    // The updater answers with the same release it downloads, so nothing is fetched twice.
    if (updater_) {
        // Repeated requests while one runs still show a single answer.
        updateCheckRequested_ = true; updater_->checkNow(true); return;
    }
    if (!updateChecker_) updateChecker_ = new UpdateChecker(this);
    if (updateChecker_->running()) return;
    connect(updateChecker_, &UpdateChecker::finished, this, [this](bool ok, const Updates::Release& latest, const QString& error) {
        showUpdateCheck(ok, latest, error, false);
    }, Qt::SingleShotConnection);
    updateChecker_->check();
}
void MainWindow::showUpdateCheck(bool ok, const Updates::Release& latest, const QString& error, bool installable) {
    if (closeApproved_) return;
    const auto current = Updates::currentVersion(); const QString releases = QString(Updates::Repository) + "/releases";
    const auto link = [](const QString& url, const QString& text) { return "<a href=\"" + url.toHtmlEscaped() + "\">" + text.toHtmlEscaped() + "</a>"; };
    QString text, name = "updateDialog";
    if (!ok) text = "Could not check for updates: " + error.toHtmlEscaped() + "<br>" + link(releases, releases);
    else if (Updates::compareVersions(current, latest.version).value_or(0) < 0) {
        // An installable update goes straight to the install choice, once it is downloaded and verified.
        if (installable && updater_ && updater_->offered() && updater_->readyVersion() == latest.version) { promptUpdateInstall(latest.version, true); return; }
        text = "CMRemote " + latest.version.toHtmlEscaped() + " is available. You have " + current + ".<br>";
        if (installable) {
            downloadingUpdate_ = latest.version; name = "updateDownloading";
            text += "Downloading it now. CMRemote asks how to install it as soon as the download is verified.<br>" + link(latest.url, "Release notes");
        } else {
            if (updater_ && !updater_->installation().supported()) text += updater_->installation().reason.toHtmlEscaped() + "<br>";
            else if (!updater_ && !updatesUnavailable_.isEmpty()) text += updatesUnavailable_.toHtmlEscaped() + "<br>";
            text += link(latest.url, "Download it from GitHub");
        }
    }
    else text = "CMRemote is up to date.<br>You have version " + current + ", the latest release.";
    showUpdateMessage(name, text, ok ? latest.version : QString());
}
void MainWindow::showUpdateMessage(const QString& name, const QString& text, const QString& version) {
    for (auto* previous : findChildren<QMessageBox*>("updateDownloading")) previous->close();
    auto* dialog = new QMessageBox(QMessageBox::NoIcon, "Check for Updates", text, QMessageBox::Ok, this);
    dialog->setObjectName(name); dialog->setProperty("latestVersion", version);
    if (name == "updateDownloading") dialog->button(QMessageBox::Ok)->setText("Hide");
    dialog->setIconPixmap(Branding::applicationIcon().pixmap(QSize(64, 64), dialog->devicePixelRatioF()));
    dialog->setTextFormat(Qt::RichText); dialog->setTextInteractionFlags(Qt::TextBrowserInteraction);
    if (auto* label = dialog->findChild<QLabel*>("qt_msgbox_label")) label->setOpenExternalLinks(true);
    dialog->setAttribute(Qt::WA_DeleteOnClose);
    // The window stays usable while the update downloads.
    if (name == "updateDownloading") { dialog->setWindowModality(Qt::NonModal); dialog->show(); } else dialog->open();
}
void MainWindow::enableAutomaticUpdates(const QString& dataDirectory) {
    if (updater_ || testMode_) return;
    AutoUpdater::Options options; options.dataDirectory = dataDirectory;
    attachUpdater(new AutoUpdater(std::move(options), this));
}
void MainWindow::attachUpdater(AutoUpdater* updater) {
    if (updater_ || !updater) return;
    updater_ = updater; updater->setParent(this);
    connect(updater_, &AutoUpdater::log, this, [this](const QString& text) { notification(text); });
    connect(updater_, &AutoUpdater::readyToInstall, this, [this](const QString& version) {
        // Check for Updates found it: offer it even if it was offered before in this run.
        const bool requested = std::exchange(downloadingUpdate_, QString()) == version;
        if (requested) for (auto* waiting : findChildren<QMessageBox*>("updateDownloading")) waiting->close();
        promptUpdateInstall(version, requested);
    });
    connect(updater_, &AutoUpdater::downloadFailed, this, [this](const QString& version, const QString& error) {
        if (closeApproved_ || std::exchange(downloadingUpdate_, QString()) != version) return;
        const QString releases = QString(Updates::Repository) + "/releases";
        showUpdateMessage("updateDialog", "CMRemote " + version.toHtmlEscaped() + " could not be downloaded: " + error.toHtmlEscaped() +
            "<br>Use Check for Updates to try again, or <a href=\"" + releases + "\">download it from GitHub</a>.", version);
    });
    connect(updater_, &AutoUpdater::preparationProgress, this, [this](int percent) {
        auto* progress = findChild<QProgressDialog*>("updateProgress");
        if (!progress) return;
        if (percent < 0) progress->setRange(0, 0);
        else { progress->setRange(0, 100); progress->setValue(percent); }
    });
    connect(updater_, &AutoUpdater::preparationFinished, this, &MainWindow::finishUpdatePreparation);
    connect(updater_, &AutoUpdater::checked, this, [this](bool ok, const Updates::Release& latest, const QString& error, bool installable) {
        if (std::exchange(updateCheckRequested_, false)) showUpdateCheck(ok, latest, error, installable);
    });
    if (updatePreferenceKnown_) updater_->setAutomatic(autoUpdate_);
}
void MainWindow::promptUpdateInstall(const QString& version, bool again) {
    // Once per version and run unless the user asks; nothing installs until the user chooses.
    if (closeApproved_ || !updater_ || !updater_->offered() || updater_->readyVersion() != version || (!again && promptedUpdate_ == version)) return;
    promptedUpdate_ = version;
    if (auto* previous = findChild<QMessageBox*>("updateReady")) previous->close();
    QString text = "CMRemote " + version + " has been downloaded and verified. Install it?\n\n"
        "Restart & Update installs it now. Install When I Quit installs it the next time you quit. "
        "Not Now asks again next time CMRemote starts; Skip This Version waits for a newer one.";
    if (updater_->installation().kind == Updates::Installation::WindowsSetup) text += "\n\nWindows asks for administrator permission to install it.";
    if (sessionCount()) text += "\n\nRestarting disconnects your open sessions.";
    auto* dialog = new QMessageBox(QMessageBox::NoIcon, "Update ready", text, QMessageBox::NoButton, this);
    dialog->setObjectName("updateReady"); dialog->setTextFormat(Qt::PlainText);
    dialog->setIconPixmap(Branding::applicationIcon().pixmap(QSize(64, 64), dialog->devicePixelRatioF()));
    auto* restart = dialog->addButton("Restart && Update", QMessageBox::AcceptRole);
    auto* onQuit = dialog->addButton("Install When I Quit", QMessageBox::AcceptRole);
    auto* skip = dialog->addButton("Skip This Version", QMessageBox::DestructiveRole);
    auto* later = dialog->addButton("Not Now", QMessageBox::RejectRole);
    // Enter, Escape or closing the dialog installs nothing.
    dialog->setDefaultButton(later); dialog->setEscapeButton(later);
    dialog->setAttribute(Qt::WA_DeleteOnClose); dialog->setWindowModality(Qt::NonModal);
    // finished also covers Escape and closing the window: both mean Not Now.
    connect(dialog, &QDialog::finished, this, [this, dialog, restart, onQuit, skip, version] {
        auto* button = dialog->clickedButton();
        if (closeApproved_ || !updater_ || updater_->readyVersion() != version) return;
        if (button == skip) { updater_->skip(); return; }
        if (button != restart && button != onQuit) { updater_->decline(); return; }
        updater_->accept(); skipUpdateOnExit_ = false;
        if (button != restart || !updater_->installOnExit()) return;
        relaunchAfterUpdate_ = true;
        notification("Update: restarting to install CMRemote " + version + ".");
        QTimer::singleShot(0, this, [this] { quit(); });
    });
    dialog->show();
}
void MainWindow::showUpdateProgress() {
    // An older Windows setup shows its own progress after CMRemote closes.
    if (!updater_->showsInstallProgress() || findChild<QProgressDialog*>("updateProgress")) return;
    auto* progress = new QProgressDialog("Installing CMRemote " + updater_->readyVersion() + "\u2026\n\nCMRemote " +
        (relaunchAfterUpdate_ ? "restarts" : "quits") + " when it is done.", QString(), 0, 0, this);
    progress->setObjectName("updateProgress"); progress->setWindowTitle("Updating CMRemote");
    progress->setCancelButton(nullptr); progress->setWindowModality(Qt::WindowModal);
    progress->setAutoClose(false); progress->setAutoReset(false); progress->setMinimumDuration(0);
    progress->setMinimumWidth(380); progress->setAttribute(Qt::WA_DeleteOnClose);
    progress->show();
}
void MainWindow::finishUpdatePreparation(bool ok, const QString& error) {
    if (auto* progress = findChild<QProgressDialog*>("updateProgress")) { progress->setObjectName({}); progress->close(); }
    if (closeApproved_) return;
    if (ok) { QTimer::singleShot(0, this, [this] { quit(); }); return; }
    const bool restart = std::exchange(relaunchAfterUpdate_, false);
    if (restart) {
        // Restart & Update could not be prepared: CMRemote stays open and usable.
        auto* dialog = new QMessageBox(QMessageBox::Warning, "Update not installed",
            "CMRemote could not prepare the update: " + error + "\n\nCMRemote stays open.", QMessageBox::Ok, this);
        dialog->setObjectName("updatePrepareFailed"); dialog->setTextFormat(Qt::PlainText);
        dialog->setAttribute(Qt::WA_DeleteOnClose); dialog->open();
        return;
    }
    auto* dialog = new QMessageBox(QMessageBox::Warning, "Update not installed",
        "CMRemote could not prepare the update: " + error + "\n\nQuit without installing it, or cancel and keep working?", QMessageBox::Cancel, this);
    dialog->setObjectName("updatePrepareFailed"); dialog->setTextFormat(Qt::PlainText);
    auto* quit = dialog->addButton("Quit Without Updating", QMessageBox::AcceptRole);
    dialog->setDefaultButton(QMessageBox::Cancel); dialog->setEscapeButton(QMessageBox::Cancel);
    dialog->setAttribute(Qt::WA_DeleteOnClose); dialog->setWindowModality(Qt::WindowModal);
    connect(dialog, &QMessageBox::buttonClicked, this, [this, quit](QAbstractButton* button) {
        if (button != quit) return;
        skipUpdateOnExit_ = true; QTimer::singleShot(0, this, &MainWindow::quit);
    });
    dialog->open();
}
namespace {
// Draws over the transparent title bar: the window title centered like a native
// title (hidden when the Quick Connect controls reach it) and a thin separator
// between the title bar and the window content.
class TitleBarDecoration final : public QWidget {
public:
    TitleBarDecoration(QMainWindow* window, QToolBar* toolbar, int height) : QWidget(window), window_(window), toolbar_(toolbar), height_(height) {
        setObjectName("titleBarDecoration"); setAttribute(Qt::WA_TransparentForMouseEvents);
        window->installEventFilter(this); toolbar->installEventFilter(this);
        connect(window, &QWidget::windowTitleChanged, this, qOverload<>(&QWidget::update));
        place();
    }
protected:
    bool eventFilter(QObject* watched, QEvent* event) override {
        if (event->type() == QEvent::Resize || event->type() == QEvent::Move || event->type() == QEvent::Show
            || event->type() == QEvent::Hide || event->type() == QEvent::LayoutRequest || event->type() == QEvent::WindowStateChange) place();
        return QWidget::eventFilter(watched, event);
    }
    void paintEvent(QPaintEvent*) override {
        QPainter painter(this);
        painter.setPen(palette().color(QPalette::Window).darker(118)); painter.drawLine(0, height() - 1, width(), height() - 1);
        QFont font = this->font(); font.setBold(true); painter.setFont(font);
        const QFontMetrics metrics(font); const auto title = window_->windowTitle();
        QRect text(0, 0, metrics.horizontalAdvance(title), height_); text.moveCenter(QPoint(width() / 2, height_ / 2));
        // Keep clear of the rightmost visible toolbar control.
        int controls = 0;
        if (toolbar_->isVisible())
            for (auto* child : toolbar_->findChildren<QWidget*>(Qt::FindDirectChildrenOnly))
                if (child->isVisible() && child->objectName() != "qt_toolbar_ext_button")
                    controls = std::max(controls, toolbar_->mapTo(window_, QPoint(child->geometry().right(), 0)).x());
        if (text.left() < controls + 16) return;
        painter.setPen(palette().color(QPalette::WindowText)); painter.drawText(text, Qt::AlignCenter, title);
    }
private:
    void place() {
        if (window_->isFullScreen()) { hide(); return; }
        const int bottom = toolbar_->isVisible() ? std::max(height_, toolbar_->mapTo(window_, QPoint(0, toolbar_->height())).y()) : height_;
        setGeometry(0, 0, window_->width(), bottom); show(); raise(); update();
    }
    QMainWindow* window_; QToolBar* toolbar_; int height_;
};
}
void MainWindow::placeQuickConnectInTitleBar() {
#ifdef Q_OS_MACOS
    // The window content extends under a transparent title bar; the toolbar row
    // starts right after the close/minimize/zoom buttons.
    setWindowFlag(Qt::ExpandedClientAreaHint, true); setWindowFlag(Qt::NoTitleBarBackgroundHint, true);
    // Qt otherwise keeps the layout below the title bar's safe area.
    setAttribute(Qt::WA_ContentsMarginsRespectsSafeArea, false);
    const auto inset = rmNativeTitleBarInset(this); if (inset.isEmpty()) return;
    quickConnectInTitleBar_ = true; titleBarHeight_ = inset.height();
    auto* toolbar = ui_->quickConnectToolbar;
    auto* spacer = new QWidget(toolbar); spacer->setObjectName("titleBarInset"); spacer->setFixedWidth(inset.width());
    spacer->setAttribute(Qt::WA_TransparentForMouseEvents);
    titleBarInset_ = toolbar->insertWidget(toolbar->actions().value(0), spacer);
    toolbar->setMovable(false); toolbar->setMinimumHeight(titleBarHeight_);
    toolbar->setProperty("inTitleBar", true); toolbar->style()->unpolish(toolbar); toolbar->style()->polish(toolbar);
    // Empty toolbar space still drags and zooms the window like a title bar.
    // So does the window's own background beside the toolbar.
    for (QWidget* area : {static_cast<QWidget*>(this), static_cast<QWidget*>(toolbar), ui_->quickConnectControls, static_cast<QWidget*>(ui_->quickConnectLabel)}) area->installEventFilter(this);
    connect(toolbar, &QToolBar::visibilityChanged, this, &MainWindow::fitTitleBar); fitTitleBar();
    new TitleBarDecoration(this, toolbar, titleBarHeight_);
#endif
}
void MainWindow::fitTitleBar() {
    if (!quickConnectInTitleBar_) return;
    // Fullscreen has no title bar: Quick Connect starts at the left edge.
    const bool titleBar = !isFullScreen();
    titleBarInset_->setVisible(titleBar);
    // Without the toolbar, keep everything below the window buttons.
    setContentsMargins(0, titleBar && ui_->quickConnectToolbar->isHidden() ? titleBarHeight_ : 0, 0, 0);
}
bool MainWindow::titleBarDrag(QObject* watched, QEvent* event) {
    if (!quickConnectInTitleBar_) return false;
    if (event->type() != QEvent::MouseButtonPress && event->type() != QEvent::MouseButtonDblClick) return false;
    auto* mouse = static_cast<QMouseEvent*>(event);
    if (watched == this) {
        const auto* toolbar = ui_->quickConnectToolbar;
        const int bottom = toolbar->isVisible() ? std::max(titleBarHeight_, toolbar->geometry().bottom() + 1) : titleBarHeight_;
        if (mouse->position().y() >= bottom) return false;
    } else if (watched != ui_->quickConnectToolbar && watched != ui_->quickConnectControls && watched != ui_->quickConnectLabel) return false;
    if (event->type() == QEvent::MouseButtonDblClick && mouse->button() == Qt::LeftButton) {
        if (isMaximized()) showNormal(); else showMaximized();
        return true;
    }
    if (event->type() == QEvent::MouseButtonPress && mouse->button() == Qt::LeftButton && windowHandle())
        return windowHandle()->startSystemMove();
    return false;
}
