#pragma once
#include "remotemanager-core/src/bridge.rs.h"
#include <QWidget>
#include <QPointer>
#include <memory>
#include "SshAuthentication.h"
#include "VncWorker.h"
#include "SshHostKeyStore.h"
#include "SshTunnel.h"
class SshWorker;
class VncDesktopView;
class SshHostKeyService;
class QDialog;
class QProgressDialog;
class QTemporaryDir;
#include "RdpTarget.h"
#include "DocumentIdentity.h"
#include "SessionClipboard.h"
class QLabel;
class QTimer;
class IdleTimeout;
class DesktopView;
class TerminalView;
class FileBrowser;
class RdpWorker;
struct RdpConfig;
// macOS leaves no window active when a session's question closes, so typing went nowhere until a click.
// Makes the question's window active again, unless the user is in another window or program.
void returnToWindow(QDialog* question);
class SessionPane final : public QWidget {
    Q_OBJECT
    Q_PROPERTY(bool clipboardSharingEnabled READ clipboardSharingEnabled WRITE setClipboardSharingEnabled NOTIFY clipboardSharingChanged)
public:
    SessionPane(const rm::SessionInfo& info, QString profile, QWidget* parent = nullptr, DocumentId document = {}, std::shared_ptr<ClipboardEndpoint> clipboard = {});
    bool clipboardSharingEnabled() const { return clipboard_->enabled(); }
    bool clipboardSharingAvailable() const { return (target_.protocol == "rdp" || target_.protocol == "vnc") && !mock_ && active_ && connected_; }
    void setClipboardSharingEnabled(bool enabled);
    DocumentId document() const { return document_; }
    ProfileReference reference() const { return {document_, profile_}; }
    ~SessionPane() override;
    QString id() const { return id_; }
    QString profile() const { return profile_; }
    bool mock() const { return mock_; }
    SessionTarget target() const { return target_; }
    bool active() const { return active_; }
    // Stopped by the user, or ended/failed on the remote side; Connect reconnects it.
    bool disconnected() const { return !active_ || ended_; }
    // The pane's current status line (connection phase or failure reason).
    QString statusDetail() const;
    // The fullscreen reconnect overlay shows the status itself and hides the line above the desktop.
    void setStatusVisible(bool visible);
    bool graphicalDesktop() const { return desktop_ && (target_.protocol == "rdp" || target_.protocol == "vnc"); }
    void event(const QString& kind, const QString& text);
    // Signs in to these jump hosts, then calls `connected`; the session started there goes
    // through them. The tunnel ends with the session.
    void startTunnel(TunnelHops hops, SshHostKeyService* trust, std::function<void()> connected);
    void startRdp(RdpConfig config);
    SshWorker* startSsh(rust::Box<rm::ssh::Authentication> authentication, SshHostKeyService* trust);
    // The certificates that decide whether a WinRM or FTP server is trusted over TLS: imported
    // authorities (DER) and the one always trusted for this host and port.
    struct ServerTrust { QList<QByteArray> authorities; std::optional<VncCertificate> pinned; };
    SshWorker* startUnauthenticated(); // Telnet, RAW or Serial, by the target's protocol
    // Serial: interrupts a device that is starting, to reach its boot loader.
    bool sendBreak();
    // WinRM or FTP, whose servers prove themselves with a certificate.
    SshWorker* startCertified(rust::Box<rm::ssh::Authentication> authentication, ServerTrust trust);
    // clipboard: share text from the start (the connection's Clipboard setting).
    // options: trusted authorities and the pinned certificate for this host; the username
    // defaults to the connection's (a username typed into the prompt wins for this tab).
    // smartSize: fill the panel (resize the server desktop, else scale to fit); false keeps
    // the server's resolution at actual size.
    VncWorker* startVnc(VncAuthentication authentication, bool clipboard = false, VncWorker::Options options = {}, bool smartSize = true);
    // The tab's SmartSize toggle (VNC); turning it off asks the server for its original size.
    bool vncSmartSize() const { return vncSmartSize_; }
    void setVncSmartSize(bool enabled);
    bool vncRetiring() const;
    void afterVncRetirement(std::function<void()> complete);
    bool sshRetiring() const;
    void afterSshRetirement(std::function<void()> complete);
    void shutdown();
    // RDP mouse capture (relative mouse for games); released by the chord or focus loss.
    bool pointerCaptureAvailable() const;
    bool pointerCaptured() const;
    void setPointerCaptured(bool captured);
signals:
    void input(QString id, QString description);
    void resized(QString id, QSize size);
    void tunnelWorkerStarted(SshWorker* worker);
    void state(QString id, QString state);
    void clipboardSharingChanged(bool enabled);
    // Title set by the remote program: untrusted plain text, possibly empty.
    void terminalTitleChanged(QString title);
    void vncSmartSizeChanged(bool enabled);
    // Security or diagnostic message for the Notifications panel.
    void notice(QString text);
    // Outcome of a remote → host file copy for the Notifications panel.
    void fileTransferNotice(QString text, bool success);
    // The user chose Always trust for this RDP, VNC, WinRM or FTP server certificate (DER).
    void certificateTrusted(QString host, quint16 port, QByteArray certificate);
protected:
    bool eventFilter(QObject* watched, QEvent* event) override;
private:
    void refreshClipboardFocus();
    void finishFileTransfer();
    void stageRemoteFiles();
    void closeReviews();
    SshWorker* startStream(std::optional<rust::Box<rm::ssh::Authentication>> authentication);
    void reviewCertificate(const QString& request, const QByteArray& certificate, const QList<QByteArray>& chain, quint64 generation, const ServerTrust& trust);
    QPointer<SshWorker> sshWorker_;
    SshTunnel* tunnel_ = nullptr;
    TunnelRoute route_;
    void closeVncPassword();
    QPointer<VncWorker> vncWorker_;
    QPointer<QDialog> vncPassword_;
    VncDesktopView* vncDesktop_ = nullptr;
    bool acceptingVncFrames_ = false;
    QString vncFailure_;
    QPointer<class RdpDesktopFit> vncFit_;
    bool vncSmartSize_ = true;
    QSize vncNativeSize_; // the server's desktop size before any resize, per connection
    // Username typed into the VeNCrypt Plain prompt, reused by Reconnect in this tab.
    QString vncUsername_;
    QPointer<SshHostKeyReview> sshReview_;
    QPointer<QDialog> certificateDialog_;
    std::shared_ptr<ClipboardEndpoint> terminalClipboard_;
    quint64 connectionGeneration_ = 0;
    SessionClipboard* clipboard_ = nullptr;
    bool connected_ = false;
    // RDP remote → host files: the newest server list, the copy in progress, and the folder
    // whose files are on the host clipboard (kept until replaced or the app exits).
    quint64 remoteFileList_ = 0, stagingList_ = 0;
    int remoteFiles_ = 0;
    ClipboardStamp remoteFilesStamp_, stagingStamp_;
    std::unique_ptr<QTemporaryDir> staging_;
    QPointer<QProgressDialog> fileTransfer_;
    QString id_, profile_;
    const DocumentId document_;
    const SessionTarget target_;
    bool mock_, active_ = true, ended_ = false;
    QLabel* status_;
    // Floats over the desktop briefly so capture never changes the desktop size.
    QLabel* captureHint_ = nullptr;
    QTimer* captureHintTimer_ = nullptr;
    IdleTimeout* idle_ = nullptr;
    DesktopView* desktop_ = nullptr;
    TerminalView* terminal_ = nullptr;
    FileBrowser* browser_ = nullptr; // SFTP and FTP
#ifdef RM_WITH_RDP
    RdpWorker* worker_ = nullptr;
    bool failureShown_ = false;
    bool acceptingFrames_ = false;
#endif
};
