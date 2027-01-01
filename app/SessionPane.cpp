#include "SessionPane.h"
#include <QScreen>
#include "Views.h"
#include "TerminalScreen.h"
#include "SshWorker.h"
#include "FileBrowser.h"
#include "VncWorker.h"
#include "VncCertificateDialog.h"
#include "VncCredentialsDialog.h"
#include "VncDesktopView.h"
#include <QApplication>
#include <QEvent>
#include "RdpWorker.h"
#include "RdpDesktopFit.h"
#include "Credentials.h"
#include "IdleTimeout.h"
#include <QDir>
#include <QGuiApplication>
#include <QLabel>
#include <QLocale>
#include <QProgressDialog>
#include <QTemporaryDir>
#include <QThread>
#include <QPointer>
#include <QTimer>
#include <QVBoxLayout>
#include <utility>
static QString qstr(const rust::String& s) { return QString::fromUtf8(s.data(), qsizetype(s.size())); }
void returnToWindow(QDialog* question) {
    if (!question->parentWidget()) return;
    QObject::connect(question, &QDialog::finished, question->parentWidget(), [window = QPointer<QWidget>(question->parentWidget()->window())] {
        // After the question has gone.
        QTimer::singleShot(0, qApp, [window] {
            if (window && window->isVisible() && !QApplication::activeWindow() && QGuiApplication::applicationState() == Qt::ApplicationActive) window->activateWindow();
        });
    });
}
SessionPane::SessionPane(const rm::SessionInfo& info, QString profile, QWidget* parent, DocumentId document, std::shared_ptr<ClipboardEndpoint> clipboard)
    : QWidget(parent), id_(qstr(info.id)), profile_(std::move(profile)), document_(document), target_(sessionTarget(info)), mock_(info.mock) {
    terminalClipboard_ = clipboard ? std::move(clipboard) : systemClipboardEndpoint();
    clipboard_ = new SessionClipboard(terminalClipboard_, this);
    installEventFilter(this);
    connect(this, &SessionPane::state, this, [this](const QString&, const QString& value) {
        if (value == "failed" || value == "disconnected") ended_ = true; else if (value == "connected") ended_ = false;
    });
    connect(qApp, &QApplication::focusChanged, this, [this] { refreshClipboardFocus(); });
    connect(qApp, &QGuiApplication::applicationStateChanged, this, [this] { refreshClipboardFocus(); });
    setContextMenuPolicy(Qt::PreventContextMenu);
    auto* layout = new QVBoxLayout(this);
    layout->setContentsMargins(0, 0, 0, 0); layout->setSpacing(0);
    status_ = new QLabel(info.mock ? "MOCK — no network connection" : protocolLabel(target_.protocol) + " — connecting", this);
    // Long status text is clipped instead of widening the pane and squeezing the docks.
    status_->setSizePolicy(QSizePolicy::Ignored, QSizePolicy::Fixed);
    status_->setObjectName("sessionStatus"); layout->addWidget(status_);
    idle_ = new IdleTimeout(this); idle_->setObjectName("rdpIdleTimeout");
    captureHint_ = new QLabel(this); captureHint_->setObjectName("sessionCaptureHint");
    captureHint_->setAttribute(Qt::WA_TransparentForMouseEvents); captureHint_->hide();
    captureHintTimer_ = new QTimer(this); captureHintTimer_->setSingleShot(true); captureHintTimer_->setInterval(3000);
    connect(captureHintTimer_, &QTimer::timeout, captureHint_, &QWidget::hide);
    if (info.graphical) {
        if (target_.protocol == "vnc") {
            vncDesktop_ = new VncDesktopView(info.mock, this); desktop_ = vncDesktop_;
            vncDesktop_->setInputEnabled(info.mock && !target_.viewOnly);
            if (info.mock) connect(vncDesktop_, &VncDesktopView::inputError, this, [this](const QString& error) {
                if (active_) { status_->setText(error); status_->show(); }
            });
        } else desktop_ = new DesktopView(info.mock, this);
        desktop_->installEventFilter(this); layout->addWidget(desktop_, 1);
        connect(desktop_, &DesktopView::mockInput, this, [this](const QString& s) { if (active_) emit input(id_, s); });
        connect(desktop_, &DesktopView::viewportChanged, this, [this](QSize s) { if (active_ && mock_) emit resized(id_, s); });
    } else if (fileProtocol(target_.protocol)) {
        browser_ = new FileBrowser(this); layout->addWidget(browser_, 1);
        connect(browser_, &FileBrowser::failed, this, [this](const QString& text) { emit fileTransferNotice(protocolLabel(target_.protocol) + " " + target_.endpoint() + ": " + text, false); });
    } else {
        terminal_ = new TerminalView(this); layout->addWidget(terminal_, 1);
        connect(terminal_, &TerminalView::mockInput, this, [this](const QString& s) { if (active_) emit input(id_, s); });
        connect(terminal_, &TerminalView::viewportChanged, this, [this](QSize s) { if (active_) emit resized(id_, s); });
    }
}
SessionPane::~SessionPane() { shutdown(); }
void SessionPane::refreshClipboardFocus() {
    clipboard_->setFocused(clipboardSharingAvailable() && desktop_ && desktop_->hasFocus() && desktop_->isVisible() &&
        desktop_->isActiveWindow() && QGuiApplication::applicationState() == Qt::ApplicationActive);
}
bool SessionPane::eventFilter(QObject* watched, QEvent* event) {
    if (event->type() == QEvent::Show || event->type() == QEvent::Hide || event->type() == QEvent::WindowActivate || event->type() == QEvent::WindowDeactivate)
        QTimer::singleShot(0, this, [this] { refreshClipboardFocus(); });
    return QWidget::eventFilter(watched, event);
}
void SessionPane::setClipboardSharingEnabled(bool enabled) {
    if (enabled && !clipboardSharingAvailable()) return;
    const bool previous = clipboard_->enabled();
    refreshClipboardFocus(); clipboard_->setEnabled(enabled);
    if (previous != clipboard_->enabled()) emit clipboardSharingChanged(clipboard_->enabled());
}
namespace {
// Files copied on the remote computer stay pasteable after their tab closes; the newest few
// folders are kept (older ones can no longer be on the clipboard) and removed at exit.
void keepUntilExit(std::unique_ptr<QTemporaryDir> folder) {
    static std::vector<std::unique_ptr<QTemporaryDir>> kept;
    kept.push_back(std::move(folder));
    while (kept.size() > 4) kept.erase(kept.begin());
}
}
void SessionPane::finishFileTransfer() {
    if (fileTransfer_) { fileTransfer_->hide(); fileTransfer_->deleteLater(); fileTransfer_.clear(); }
    staging_.reset();
}
void SessionPane::stageRemoteFiles() {
#ifdef RM_WITH_RDP
    if (staging_ || !worker_ || !connected_ || !clipboard_->enabled() || !remoteFiles_) return;
    auto folder = std::make_unique<QTemporaryDir>(QDir::temp().filePath("CMRemote-clipboard-XXXXXX"));
    if (!folder->isValid()) {
        emit fileTransferNotice("Could not create a temporary folder for files copied on the remote computer: " + folder->errorString(), false);
        return;
    }
    staging_ = std::move(folder); stagingList_ = remoteFileList_; stagingStamp_ = remoteFilesStamp_;
    // Small copies finish silently; anything slower shows progress and Cancel.
    auto* progress = new QProgressDialog("Copying files from the remote computer…", "Cancel", 0, 1000, this);
    progress->setObjectName("remoteFilesProgress"); progress->setWindowTitle("Copy Remote Files");
    progress->setAutoClose(false); progress->setAutoReset(false); progress->setMinimumDuration(1000); progress->setValue(0);
    QPointer<RdpWorker> worker = worker_;
    connect(progress, &QProgressDialog::canceled, worker, [worker] { if (worker) worker->cancelDownload(); });
    fileTransfer_ = progress;
    worker_->downloadFiles(staging_->path(), stagingList_);
#endif
}
QString SessionPane::statusDetail() const { return status_ ? status_->text() : QString(); }
void SessionPane::setStatusVisible(bool visible) { status_->setVisible(visible); }
void SessionPane::event(const QString& kind, const QString& text) {
    if (!active_) return;
    status_->setText("MOCK — " + text);
    if (desktop_) desktop_->report(text);
    if (terminal_) terminal_->report(text);
    if (kind == "state") emit state(id_, text);
}
void SessionPane::shutdown() {
    if (!active_) return;
    // Release while this worker/generation is still current, then disable input.
    if (vncDesktop_) { vncDesktop_->releaseInput(); vncDesktop_->setInputEnabled(false); }
    setClipboardSharingEnabled(false); clipboard_->reset(); connected_ = false;
    finishFileTransfer(); remoteFiles_ = 0;
    active_ = false; ++connectionGeneration_;
    acceptingVncFrames_ = false;
    closeVncPassword();
    if (vncWorker_) vncWorker_->stop();
    closeReviews();
    if (sshWorker_) sshWorker_->stop();
    if (terminal_) terminal_->setInputEnabled(false);
    if (browser_) browser_->setBackend({});
    if (desktop_) desktop_->resetRemoteCursor();
#ifdef RM_WITH_RDP
    acceptingFrames_ = false;
    if (idle_) idle_->stop();
    if (desktop_) { desktop_->setPointerCaptured(false); desktop_->setPointerCaptureAllowed(false); }
    if (worker_) {
        worker_->stop();
        // Credential prompts answer "cancel" to the stopping worker.
        for (auto* dialog : findChildren<QDialog*>()) dialog->reject();
        worker_->wait(); delete worker_; worker_ = nullptr;
    }
#endif
    if (tunnel_) tunnel_->stop();
    status_->setText("Disconnected — use Reconnect or close this tab"); status_->show();
}
bool SessionPane::pointerCaptureAvailable() const { return desktop_ && target_.protocol == "rdp" && !mock_ && active_ && connected_; }
bool SessionPane::pointerCaptured() const { return desktop_ && desktop_->pointerCaptured(); }
void SessionPane::setPointerCaptured(bool captured) {
    if (!desktop_ || (captured && !pointerCaptureAvailable())) return;
    desktop_->setPointerCaptured(captured);
}
void SessionPane::startTunnel(TunnelHops hops, SshHostKeyService* trust, std::function<void()> connected) {
    if (mock_ || tunnel_) return;
    active_ = true; ended_ = false; tunnel_ = new SshTunnel(trust, this);
    connect(tunnel_, &SshTunnel::workerStarted, this, &SessionPane::tunnelWorkerStarted);
    connect(tunnel_, &SshTunnel::progress, this, [this](const QString& text) { status_->setText(text); status_->show(); emit state(id_, "connecting"); });
    connect(tunnel_, &SshTunnel::ready, this, [this, connected = std::move(connected)](const TunnelRoute& route) { route_ = route; connected(); });
    connect(tunnel_, &SshTunnel::failed, this, [this](const QString& text) {
        // A session that already runs through the tunnel notices the end by itself.
        if (!route_.direct()) { emit notice(text); return; }
        status_->setText(text); status_->show(); emit state(id_, "failed");
    });
    connect(this, &SessionPane::state, tunnel_, [this](const QString&, const QString& value) { if (value == "failed" || value == "disconnected") tunnel_->stop(); });
    tunnel_->start(std::move(hops));
}
void SessionPane::startRdp(RdpConfig config) {
#ifdef RM_WITH_RDP
    if (worker_) shutdown();
    if (!desktop_) return;
    setClipboardSharingEnabled(false); clipboard_->reset(); connected_ = false;
    const bool clipboardConsent = config.clipboard;
    const auto generation = ++connectionGeneration_;
    active_ = true; ended_ = false; acceptingFrames_ = true;
    desktop_->resetRemoteCursor(); desktop_->setFrame({});
    desktop_->setPerformanceTrace(config.performance);
    layout()->activate(); config.panelSize = desktop_->size();
    if (const auto* screen = desktop_->screen()) config.screenSize = screen->size();
    config.devicePixelRatio = desktop_->devicePixelRatioF();
    const auto options = config.options; config.via = route_;
    desktop_->setFullResolution(options.fullResolutionApplies());
    // The desktop size to ask for, in remote pixels: the panel at the screen's density.
    const auto remoteSize = [this, options](QSize panel) {
        const auto density = options.pixelDensity(desktop_->devicePixelRatioF());
        return QSize(qRound(panel.width() * density), qRound(panel.height() * density));
    };
    worker_ = new RdpWorker(std::move(config), this);
    QPointer<RdpWorker> worker = worker_;
    auto current = [this, worker, generation] {
        return active_ && worker && worker_ == worker && generation == connectionGeneration_;
    };
    const auto failure = std::make_shared<QString>(); failureShown_ = false;
    auto* desktopFit = new RdpDesktopFit(worker_);
    desktopFit->setViewport(remoteSize(desktop_->size()));
    connect(worker_, &RdpWorker::frameAvailable, this, [this, worker, current, desktopFit, failure] {
        if (!current() || !acceptingFrames_ || !worker->isRunning()) return;
        const auto update = worker->takeUpdate();
        if (update.patches.empty()) return;
        if (!desktop_->applyUpdate(update)) {
            desktopFit->setConnected(false);
            acceptingFrames_ = false; desktop_->resetRemoteCursor(); setClipboardSharingEnabled(false); connected_ = false; worker->stop();
            *failure = "RDP desktop update rejected; closing session"; status_->setText(*failure); status_->show(); return;
        }
        desktopFit->setDesktop(desktop_->frame().size());
    }, Qt::QueuedConnection);
    connect(worker_, &RdpWorker::cursorAvailable, this, [this, worker, current] {
        if (!current() || !acceptingFrames_ || !worker->isRunning()) return;
        if (auto cursor = worker->takeCursor()) desktop_->setRemoteCursor(std::move(*cursor));
    }, Qt::QueuedConnection);
    connect(worker_, &RdpWorker::stateChanged, this, [this, current, clipboardConsent, desktopFit, failure](QString s, QString detail) {
        if (!current()) return;
        // The worker also reports the end of a session that failed. The reason must stay on screen.
        if (s == "disconnected" && !failure->isEmpty()) { if (failureShown_) return; s = "failed"; detail = *failure; }
        if (s == "failed") { if (failure->isEmpty()) *failure = detail; else detail = *failure; failureShown_ = true; }
        desktopFit->setConnected(s == "connected");
        if (s == "connected") idle_->start(); else idle_->stop();
        if (s == "disconnected" || s == "failed") {
            desktop_->setPointerCaptured(false);
            acceptingFrames_ = false; desktop_->resetRemoteCursor(); setClipboardSharingEnabled(false); clipboard_->reset(); connected_ = false;
            finishFileTransfer(); remoteFiles_ = 0;
        } else if (s == "connected") { connected_ = true; refreshClipboardFocus(); setClipboardSharingEnabled(clipboardConsent); }
        status_->setText(detail); status_->setVisible(s != "connected"); emit state(id_, s);
    }, Qt::QueuedConnection);
    connect(worker_, &RdpWorker::credentialsRequired, this, [this, worker, current](bool gateway, const QString& endpoint, const QString& username, const QString& domain) {
        if (!current()) { if (worker) worker->provideCredentials(std::nullopt); return; }
        PromptCredentialProvider provider;
        auto* dialog = provider.request(this, {(gateway ? "RDP gateway " : "RDP server ") + endpoint, username, true, domain, false},
            [worker](std::optional<TransientCredentials> credentials) { if (worker) worker->provideCredentials(std::move(credentials)); });
        if (dialog) dialog->setObjectName(gateway ? "rdpGatewayCredentials" : "rdpServerCredentials");
    }, Qt::QueuedConnection);
    connect(worker_, &RdpWorker::certificateReviewRequired, this, [this, worker, current](bool gateway, const VncCertificateReview& review) {
        if (!current()) { if (worker) worker->answerCertificate(false); return; }
        const QString label = gateway ? "RDP gateway" : "RDP";
        status_->setText(label + " — review the server certificate"); status_->show();
        auto* dialog = new VncCertificateDialog(review, [this, worker, current, review](VncWorker::CertificateTrust answer) {
            certificateDialog_.clear();
            if (!current()) { if (worker) worker->answerCertificate(false); return; }
            if (answer == VncWorker::CertificateTrust::Always) emit certificateTrusted(review.host, review.port, review.certificate.der);
            if (answer != VncWorker::CertificateTrust::Reject) status_->setText("RDP — connecting");
            worker->answerCertificate(answer != VncWorker::CertificateTrust::Reject);
        }, this, label);
        certificateDialog_ = dialog; returnToWindow(dialog); dialog->show(); dialog->raise(); dialog->activateWindow();
    }, Qt::QueuedConnection);
    connect(desktop_, &DesktopView::viewportChanged, desktopFit, [desktopFit, remoteSize](QSize size) { desktopFit->setViewport(remoteSize(size)); });
    connect(desktopFit, &RdpDesktopFit::resizeRequested, this, [this, current, options](QSize size) {
        if (current()) worker_->resizeDesktop(size, options.desktopScale(desktop_->devicePixelRatioF()));
    });
    connect(worker_, &RdpWorker::resizeAvailable, this, [current, desktopFit](bool ready) {
        if (current()) desktopFit->setAvailable(ready);
    }, Qt::QueuedConnection);
    // Idle = no local keyboard, text, pointer or wheel input to this session (V104).
    idle_->configure(options.idleMinutes);
    idle_->disconnect(); disconnect(desktop_, nullptr, idle_, nullptr);
    connect(idle_, &IdleTimeout::expired, this, [this, current] {
        if (!current()) return;
        const auto minutes = idle_->minutes();
        emit state(id_, "disconnected"); shutdown();
        status_->setText(QString("Disconnected after %1 minute%2 without input (Minutes to Idle). Use Reconnect or close this tab.")
            .arg(minutes).arg(minutes == 1 ? "" : "s"));
    });
    connect(desktop_, &DesktopView::keyInput, idle_, &IdleTimeout::activity);
    connect(desktop_, &DesktopView::textInput, idle_, &IdleTimeout::activity);
    connect(desktop_, &DesktopView::pointerInput, idle_, &IdleTimeout::activity);
    desktop_->setRelativePointerSupported(false); desktop_->setPointerCaptureAllowed(true);
    disconnect(desktop_, &DesktopView::pointerCaptureChanged, this, nullptr);
    connect(desktop_, &DesktopView::pointerCaptureChanged, this, [this](bool captured) {
        captureHint_->setText(QString("Mouse captured — press %1 to release").arg(DesktopView::captureChordText()));
        if (!captured) { captureHintTimer_->stop(); captureHint_->hide(); return; }
        captureHint_->adjustSize(); captureHint_->move((width() - captureHint_->width()) / 2, 12);
        captureHint_->show(); captureHint_->raise(); captureHintTimer_->start();
    });
    connect(worker_, &RdpWorker::relativePointerAvailable, this, [this, current](bool available) {
        if (current()) desktop_->setRelativePointerSupported(available);
    }, Qt::QueuedConnection);
    connect(worker_, &RdpWorker::remotePointerMoved, this, [this, current](QPoint position) {
        if (current()) desktop_->setRemotePointerPosition(position);
    }, Qt::QueuedConnection);
    connect(desktop_, &DesktopView::relativePointerInput, worker_, &RdpWorker::relativePointer);
    connect(desktop_, &DesktopView::keyInput, worker_, &RdpWorker::key);
    connect(desktop_, &DesktopView::textInput, worker_, &RdpWorker::text);
    connect(desktop_, &DesktopView::pointerInput, worker_, &RdpWorker::pointer);
    // Negotiation is inert until this session has explicit consent and a current route.
    worker_->configureClipboard({});
    connect(clipboard_, &SessionClipboard::configure, worker_, &RdpWorker::configureClipboard);
    connect(clipboard_, &SessionClipboard::localText, worker_, &RdpWorker::clipboardText);
    connect(clipboard_, &SessionClipboard::localFiles, worker_, &RdpWorker::clipboardFiles);
    connect(worker_, &RdpWorker::clipboardNotice, this, [this, current](const QString& text) { if (current()) emit notice(text); }, Qt::QueuedConnection);
    // A remote file copy is saved to a temporary folder, then those files go on the host clipboard.
    connect(worker_, &RdpWorker::remoteFilesChanged, this, [this, current](quint64 list, int files, quint64, ClipboardStamp stamp) {
        if (!current()) return;
        remoteFileList_ = list; remoteFiles_ = files; remoteFilesStamp_ = stamp;
        stageRemoteFiles(); // a copy in progress for an older list is stopped by the worker and restarts below
    }, Qt::QueuedConnection);
    connect(worker_, &RdpWorker::fileTransferProgress, this, [this, current](quint64 done, quint64 total) {
        if (!current() || !fileTransfer_) return;
        const QLocale locale;
        fileTransfer_->setValue(total ? int(qMin<quint64>(1000, done / qMax<quint64>(1, total / 1000))) : 0);
        fileTransfer_->setLabelText(QString("Copying files from the remote computer… %1 of %2")
            .arg(locale.formattedDataSize(qint64(done)), locale.formattedDataSize(qint64(total))));
    }, Qt::QueuedConnection);
    connect(worker_, &RdpWorker::fileTransferFinished, this, [this, current](bool success, const QString& message) {
        if (!current() || !staging_) return;
        auto folder = std::move(staging_); finishFileTransfer();
        if (stagingList_ != remoteFileList_) { stageRemoteFiles(); return; } // superseded by a newer remote copy
        if (!success) { emit fileTransferNotice(message, false); return; }
        QStringList paths;
        for (const auto& entry : QDir(folder->path()).entryInfoList(QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden | QDir::System, QDir::Name))
            paths << entry.absoluteFilePath();
        clipboard_->receiveFiles(paths, stagingStamp_);
        keepUntilExit(std::move(folder));
    }, Qt::QueuedConnection);
    connect(worker_, &RdpWorker::clipboardAvailable, this, [this, worker, current] {
        if (!current()) return;
        auto delivery = worker->takeClipboard();
        if (connected_ && clipboard_->enabled() && delivery) clipboard_->receive(std::move(*delivery));
    }, Qt::QueuedConnection);
    worker_->start(); desktop_->setFocus();
#else
    Q_UNUSED(config);
#endif
}
void SessionPane::closeVncPassword() { auto dialog = vncPassword_; vncPassword_.clear(); if (dialog) dialog->reject(); }
bool SessionPane::vncRetiring() const { return bool(vncWorker_); }
void SessionPane::afterVncRetirement(std::function<void()> complete) {
    if (!vncWorker_) { QTimer::singleShot(0, this, std::move(complete)); return; }
    connect(vncWorker_, &VncWorker::finished, this, [complete = std::move(complete)](quint64) { complete(); }, Qt::SingleShotConnection);
}
VncWorker* SessionPane::startVnc(VncAuthentication authentication, bool clipboardConsent, VncWorker::Options options, bool smartSize) {
    if (!vncDesktop_ || mock_ || vncWorker_ || target_.protocol != "vnc") return nullptr;
    setClipboardSharingEnabled(false); clipboard_->reset(); connected_ = false;
    vncDesktop_->setInputEnabled(false); desktop_->resetRemoteCursor(); desktop_->setFrame({});
    active_ = true; ended_ = false; acceptingVncFrames_ = true; vncFailure_.clear();
    const auto generation = ++connectionGeneration_;
    const bool savedPassword = authentication.password.has_value();
    vncSmartSize_ = smartSize; vncNativeSize_ = {}; vncDesktop_->setActualSize(!smartSize); emit vncSmartSizeChanged(smartSize);
    if (!vncUsername_.isEmpty()) options.username = vncUsername_;
    else if (options.username.isEmpty()) options.username = target_.username;
    options.via = route_;
    auto* worker = new VncWorker(target_, std::move(authentication), generation, std::move(options));
    vncWorker_ = worker;
    connect(worker, &VncWorker::finished, worker, &QObject::deleteLater);
    connect(worker, &VncWorker::finished, this, [this, worker](quint64) { if (vncWorker_ == worker) vncWorker_.clear(); });
    connect(worker, &VncWorker::securityWarning, this, [this, worker](const QString& text) { if (vncWorker_ == worker) emit notice(text); });
    const auto current = [this, worker, generation] { return active_ && vncWorker_ == worker && connectionGeneration_ == generation; };
    const auto failInput = [this, worker](const QString& error) {
        connected_ = false; acceptingVncFrames_ = false; vncDesktop_->setInputEnabled(false);
        setClipboardSharingEnabled(false); clipboard_->reset();
        desktop_->resetRemoteCursor(); worker->stop();
        vncFailure_ = error.isEmpty() ? "VNC input could not be delivered; closing session" : error;
        status_->setText(vncFailure_); status_->show();
        emit state(id_, "failed");
    };
    connect(vncDesktop_, &VncDesktopView::inputError, worker, [current, failInput](const QString& error) {
        if (current()) failInput(error);
    });
    connect(vncDesktop_, &VncDesktopView::vncKeyInput, worker, [this, worker, current, generation, failInput](quint32 keysym, bool down) {
        if (!current() || !connected_ || target_.viewOnly) return;
        QString error; if (!worker->key(keysym, down, generation, &error)) failInput(error);
    });
    connect(vncDesktop_, &VncDesktopView::vncPointerInput, worker, [this, worker, current, generation, failInput](quint8 mask, quint16 x, quint16 y) {
        if (!current() || !connected_ || target_.viewOnly) return;
        QString error; if (!worker->pointer(mask, x, y, generation, &error)) failInput(error);
    });
    // Like RDP automatic resize: the server desktop follows the pane when it supports
    // ExtendedDesktopSize; otherwise (or view-only) the desktop is scaled to fit.
    auto* desktopFit = new RdpDesktopFit(worker); vncFit_ = desktopFit;
    desktopFit->setViewport(desktop_->size());
    connect(desktop_, &DesktopView::viewportChanged, desktopFit, &RdpDesktopFit::setViewport);
    connect(desktopFit, &RdpDesktopFit::resizeRequested, worker, [worker, current](QSize size) { if (current()) worker->resizeDesktop(size); });
    connect(worker, &VncWorker::resizeAvailable, desktopFit, [desktopFit, current](bool available) { if (current()) desktopFit->setAvailable(available); });
    connect(worker, &VncWorker::frameAvailable, this, [this, worker, current, generation, desktopFit](quint64 deliveryGeneration) {
        if (deliveryGeneration != generation || !current() || !acceptingVncFrames_) return;
        const auto update = worker->takeUpdate();
        if (update.patches.empty()) return;
        if (!desktop_->applyUpdate(update)) {
            acceptingVncFrames_ = false; connected_ = false; vncDesktop_->setInputEnabled(false);
            setClipboardSharingEnabled(false); clipboard_->reset();
            desktop_->resetRemoteCursor(); worker->stop();
            vncFailure_ = "VNC desktop update rejected; closing session";
            status_->setText(vncFailure_); status_->show(); emit state(id_, "failed"); return;
        }
        if (!vncNativeSize_.isValid()) vncNativeSize_ = desktop_->frame().size();
        desktopFit->setDesktop(desktop_->frame().size());
    });
    connect(worker, &VncWorker::cursorAvailable, this, [this, worker, current, generation](quint64 deliveryGeneration) {
        if (deliveryGeneration != generation || !current() || !acceptingVncFrames_) return;
        if (auto cursor = worker->takeCursor()) desktop_->setRemoteCursor(std::move(*cursor));
    });
    // Text clipboard follows the connection's Clipboard setting and the tab action.
    worker->configureClipboard({});
    connect(clipboard_, &SessionClipboard::configure, worker, &VncWorker::configureClipboard);
    connect(clipboard_, &SessionClipboard::localText, worker, &VncWorker::clipboardText);
    connect(worker, &VncWorker::clipboardAvailable, this, [this, worker, current, generation](quint64 deliveryGeneration) {
        if (deliveryGeneration != generation || !current()) return;
        auto delivery = worker->takeClipboard();
        if (connected_ && clipboard_->enabled() && delivery) clipboard_->receive(std::move(*delivery));
    });
    connect(worker, &VncWorker::phaseChanged, this, [this, worker, current, generation, desktopFit, clipboardConsent, savedPassword](VncWorker::Phase phase, const QString& error, quint64 deliveryGeneration) {
        if (deliveryGeneration != generation || !current()) return;
        if (phase == VncWorker::Phase::PasswordRequired) {
            const bool username = worker->prompt() == VncWorker::Prompt::UsernamePassword;
            status_->setText(username ? "VNC — username and password required" : "VNC — password required"); status_->show();
            emit state(id_, "connecting");
            if (vncPassword_) return;
            auto* dialog = new VncCredentialsDialog([this, worker, current, generation](std::optional<VncCredentials> credentials) {
                if (!current() || !vncPassword_) return;
                vncPassword_.clear();
                // Cancel ends this connection attempt; the tab stays for Reconnect.
                if (!credentials) { shutdown(); emit state(id_, "disconnected"); return; }
                if (!credentials->username.isEmpty()) vncUsername_ = credentials->username;
                QString failure;
                if (!worker->credentials(credentials->username, std::move(credentials->password), generation, &failure)) {
                    status_->setText(failure.isEmpty() ? "VNC credentials could not be delivered" : failure); status_->show();
                }
            }, this, {username, worker->promptUsername(), savedPassword});
            // show(), not open(): open() forces window modality, which is a title-less sheet on macOS.
            vncPassword_ = dialog; returnToWindow(dialog); dialog->show(); dialog->raise(); dialog->activateWindow(); return;
        }
        if (phase == VncWorker::Phase::CertificateReview) {
            status_->setText("VNC — review the server certificate"); status_->show();
            emit state(id_, "connecting");
            if (vncPassword_) return;
            const auto review = worker->certificateReview();
            auto* dialog = new VncCertificateDialog(review, [this, worker, current, generation, review](VncWorker::CertificateTrust trust) {
                if (!current() || !vncPassword_) return;
                vncPassword_.clear();
                if (trust == VncWorker::CertificateTrust::Always) emit certificateTrusted(review.host, review.port, review.certificate.der);
                worker->trustCertificate(trust, generation);
            }, this);
            vncPassword_ = dialog; returnToWindow(dialog); dialog->show(); dialog->raise(); dialog->activateWindow(); return;
        }
        closeVncPassword();
        const bool wasConnected = connected_;
        connected_ = phase == VncWorker::Phase::Connected && vncFailure_.isEmpty();
        desktopFit->setConnected(connected_ && !target_.viewOnly && vncSmartSize_);
        vncDesktop_->setInputEnabled(connected_ && !target_.viewOnly);
        QString stateName = "connecting", detail = "VNC — connecting";
        if (connected_) {
            stateName = "connected";
            detail = "VNC — connected" + QString(target_.viewOnly ? ", view-only" : "") + " (" + worker->security() +
                (worker->encrypted() ? ", encrypted" : ", UNENCRYPTED") + (worker->identity().isEmpty() ? QString() : ", " + worker->identity()) + ")";
            if (!wasConnected) { refreshClipboardFocus(); setClipboardSharingEnabled(clipboardConsent); }
        }
        else if (phase == VncWorker::Phase::Resolving) detail = "VNC — resolving host";
        else if (phase == VncWorker::Phase::Handshaking) detail = "VNC — authenticating";
        else if (phase == VncWorker::Phase::Failed || phase == VncWorker::Phase::Disconnected || phase == VncWorker::Phase::Cancelled) {
            acceptingVncFrames_ = false; desktop_->resetRemoteCursor();
            setClipboardSharingEnabled(false); clipboard_->reset();
            stateName = phase == VncWorker::Phase::Failed ? "failed" : "disconnected";
            detail = error.isEmpty() ? "VNC — disconnected; use Reconnect or close this tab" : error;
        }
        if (!vncFailure_.isEmpty()) detail = vncFailure_;
        // Like RDP, a connected desktop uses the whole pane.
        status_->setText(detail); status_->setVisible(!connected_); emit state(id_, stateName);
    });
    desktop_->setFocus(); return worker;
}
void SessionPane::setVncSmartSize(bool enabled) {
    if (!vncDesktop_ || vncSmartSize_ == enabled) return;
    vncSmartSize_ = enabled; vncDesktop_->setActualSize(!enabled);
    if (vncFit_) vncFit_->setConnected(connected_ && !target_.viewOnly && enabled);
    // Off restores the resolution the server started with, when it supports resizing.
    if (!enabled && connected_ && !target_.viewOnly && vncWorker_ && vncNativeSize_.isValid() && desktop_->frame().size() != vncNativeSize_)
        vncWorker_->resizeDesktop(vncNativeSize_);
    emit vncSmartSizeChanged(enabled);
}
bool SessionPane::sshRetiring() const { return bool(sshWorker_); }
void SessionPane::afterSshRetirement(std::function<void()> complete) {
    if (!sshWorker_) { QTimer::singleShot(0, this, std::move(complete)); return; }
    connect(sshWorker_, &SshWorker::finished, this, [complete = std::move(complete)](quint64) { complete(); }, Qt::SingleShotConnection);
}
SshWorker* SessionPane::startSsh(rust::Box<rm::ssh::Authentication> authentication, SshHostKeyService* trust) {
    if (!trust) return nullptr;
    auto* worker = startStream(std::move(authentication)); if (!worker) return nullptr;
    const auto generation = connectionGeneration_;
    connect(worker, &SshWorker::hostKey, this, [this, worker, generation, trust = QPointer<SshHostKeyService>(trust)](const QString& request, SshHostKey key, quint64 delivered) {
        const auto current = [this, worker, generation] { return active_ && sshWorker_ == worker && connectionGeneration_ == generation; };
        if (!current()) return;
        delete sshReview_; sshReview_ = new SshHostKeyReview(trust, std::move(key), delivered, this);
        connect(sshReview_, &SshHostKeyReview::answered, this, [this, current, request, delivered](bool allowed, const QString& error) {
            if (!current()) return;
            if (!error.isEmpty()) emit notice(error);
            sshWorker_->answerHost(request, delivered, allowed);
        });
    });
    return worker;
}
SshWorker* SessionPane::startUnauthenticated() { return passwordlessProtocol(target_.protocol) ? startStream(std::nullopt) : nullptr; }
bool SessionPane::sendBreak() { return active_ && sshWorker_ && target_.protocol == "serial" && sshWorker_->sendBreak(connectionGeneration_); }
SshWorker* SessionPane::startCertified(rust::Box<rm::ssh::Authentication> authentication, ServerTrust trust) {
    auto* worker = startStream(std::move(authentication)); if (!worker) return nullptr;
    const auto generation = connectionGeneration_;
    connect(worker, &SshWorker::hostCertificate, this, [this, worker, generation, trust = std::move(trust)](const QString& request, const QByteArray& certificate, const QList<QByteArray>& chain, quint64) {
        if (active_ && sshWorker_ == worker && connectionGeneration_ == generation) reviewCertificate(request, certificate, chain, generation, trust);
    });
    return worker;
}
void SessionPane::reviewCertificate(const QString& request, const QByteArray& certificate, const QList<QByteArray>& chain, quint64 generation, const ServerTrust& trust) {
    const auto described = describeVncCertificate(certificate);
    if (!described) { sshWorker_->answerHost(request, generation, false); return; }
    struct Checked { VncVerification result; }; auto checked = std::make_shared<Checked>();
    // The platform's trust store can take a while to answer.
    auto* check = QThread::create([checked, host = target_.host, certificate, chain, authorities = trust.authorities] {
        checked->result = verifyVncCertificate(host, certificate, chain, authorities);
    });
    connect(check, &QThread::finished, check, &QObject::deleteLater);
    connect(check, &QThread::finished, this, [this, checked, request, generation, described = *described, pinned = trust.pinned] {
        const auto waiting = [this, generation] { return active_ && sshWorker_ && connectionGeneration_ == generation && sshWorker_->phase() == SshWorker::Phase::WaitingTrust; };
        if (!waiting()) return;
        if (checked->result.trusted || (pinned && pinned->sha256 == described.sha256)) { sshWorker_->answerHost(request, generation, true); return; }
        status_->setText(protocolLabel(target_.protocol) + " — review the server certificate"); status_->show();
        const VncCertificateReview review{target_.host, target_.port, described, checked->result.reason, pinned};
        auto* dialog = new VncCertificateDialog(review, [this, waiting, request, generation, review](VncWorker::CertificateTrust answer) {
            certificateDialog_.clear(); if (!waiting()) return;
            if (answer == VncWorker::CertificateTrust::Always) emit certificateTrusted(review.host, review.port, review.certificate.der);
            sshWorker_->answerHost(request, generation, answer != VncWorker::CertificateTrust::Reject);
        }, this, protocolLabel(target_.protocol));
        certificateDialog_ = dialog; returnToWindow(dialog); dialog->show(); dialog->raise(); dialog->activateWindow();
    });
    check->start();
}
SshWorker* SessionPane::startStream(std::optional<rust::Box<rm::ssh::Authentication>> authentication) {
    if ((!terminal_ && !browser_) || mock_ || sshWorker_) return nullptr;
    const auto label = protocolLabel(target_.protocol); const bool readable = telnetProtocol(target_.protocol) || (target_.protocol == "ftp" && target_.ftpSecurity == "none");
    if (terminal_) {
        terminal_->initializeTerminal(terminalClipboard_); terminal_->setInputEnabled(false);
        terminal_->setPasteReturns(passwordlessProtocol(target_.protocol));
    }
    connected_ = false; active_ = true; ended_ = false;
    const auto generation = ++connectionGeneration_;
    auto* worker = new SshWorker(target_, std::move(authentication), generation, nullptr, {}, route_);
    sshWorker_ = worker;
    connect(worker, &SshWorker::finished, worker, &QObject::deleteLater);
    connect(worker, &SshWorker::finished, this, [this, worker](quint64) { if (sshWorker_ == worker) sshWorker_.clear(); });
    const auto current = [this, worker, generation] { return active_ && sshWorker_ == worker && connectionGeneration_ == generation; };
    if (terminal_) {
        terminal_->setInputSink([this, current, generation](const QByteArray& bytes) { return current() && connected_ && sshWorker_->input(bytes, generation); });
        connect(terminal_, &TerminalView::cellsChanged, worker, [worker, generation](quint16 rows, quint16 columns) { worker->resize(rows, columns, generation); });
        connect(terminal_, &TerminalView::bell, this, [] { QApplication::beep(); });
        connect(terminal_, &TerminalView::titleChanged, this, &SessionPane::terminalTitleChanged);
        connect(terminal_, &TerminalView::inputError, this, [this](const QString& error) { status_->setText(error); status_->show(); });
        connect(worker, &SshWorker::output, this, [this, current, label](const QByteArray& bytes, quint64) {
            if (!current()) return;
            if (!terminal_->append(bytes)) { status_->setText(label + " terminal output exceeded supported limits."); status_->show(); shutdown(); emit state(id_, "failed"); }
        });
    } else connect(worker, &SshWorker::fileEvent, this, [this, current](const RemoteFileEvent& event, quint64) { if (current()) browser_->fileEvent(event); });
    connect(worker, &SshWorker::phaseChanged, this, [this, current, worker, generation, label, readable](SshWorker::Phase phase, const QString& error, quint64) {
        if (!current()) return;
        connected_ = phase == SshWorker::Phase::Connected; if (terminal_) terminal_->setInputEnabled(connected_);
        else browser_->setBackend(!connected_ ? FileBrowser::Backend{} : FileBrowser::Backend{[worker = QPointer<SshWorker>(worker), generation](const RemoteFileRequest& request) { return worker ? worker->requestFile(request, generation) : 0; },
            [worker = QPointer<SshWorker>(worker), generation](quint64 id) { if (worker) worker->cancelFile(id, generation); }, &SshWorker::localFileName});
        QString stateName = "connecting", detail = label + " — connecting";
        if (connected_) {
            stateName = "connected"; detail = label + (readable ? " — connected, UNENCRYPTED" : " — connected");
            if (readable) emit notice(label + " to " + target_.endpoint() + " is not encrypted. Others on the network can read " + (terminal_ ? "what you type, including passwords." : "your password and the files."));
            if (terminal_) { const auto size = terminal_->screen()->cells(); worker->resize(quint16(size.height()), quint16(size.width()), generation); }
        } else if (phase == SshWorker::Phase::WaitingTrust) detail = sshProtocol(target_.protocol) ? label + " — verify server key" : label + " — checking the server certificate";
        else if (phase == SshWorker::Phase::Authenticating) detail = label + " — authenticating";
        else if (phase == SshWorker::Phase::Failed || phase == SshWorker::Phase::Disconnected || phase == SshWorker::Phase::Cancelled) {
            closeReviews(); stateName = phase == SshWorker::Phase::Failed ? "failed" : "disconnected";
            detail = error.isEmpty() ? label + " — disconnected; use Reconnect or close this tab" : error;
        }
        status_->setText(detail); status_->setVisible(!connected_); emit state(id_, stateName);
    });
    // After waiting for a tunnel, the user may be typing somewhere else.
    if (const auto* focus = QApplication::focusWidget(); route_.direct() || !focus || isAncestorOf(focus)) { if (terminal_) terminal_->setFocus(); else browser_->setFocus(); }
    return worker;
}
void SessionPane::closeReviews() {
    delete sshReview_;
    auto review = certificateDialog_; certificateDialog_.clear(); if (review) review->reject();
}
