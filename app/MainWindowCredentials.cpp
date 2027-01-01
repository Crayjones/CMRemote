#include "MainWindow.h"
#include "FullscreenWindow.h"
#include "DockAreaWidget.h"
#include "DockWidget.h"
#include "Shell.h"
#include "SessionPane.h"
#include "SshCredentialsDialog.h"
#include "VncAuthentication.h"
#include <exception>
#include <QDialog>
#include <QJsonArray>
#include <QTimer>

std::optional<SessionTarget> MainWindow::committedTarget(const QString& id) const {
    const auto profile = profiles_.value(id), effective = profile.value("effective").toObject();
    if (profile.value("kind") != "connection") return std::nullopt;
    return normalizeSessionTarget(sessionTarget(effective));
}
bool MainWindow::validAttempt(const Attempt& attempt) const {
    if (!attempt || credentialAttempt_ != attempt || attempt->token != credentialToken_ || closeApproved_) return false;
    if (attempt->replacing && (!attempt->page || !isOpenPane(attempt->page))) return false;
    if (!attempt->profile.isEmpty()) {
        const auto doc = context(attempt->document);
        if (!doc || doc->status().generation != attempt->generation || doc->status().revision != attempt->revision) return false;
        const auto effective = doc->profiles().value(attempt->profile).value("effective").toObject();
        const auto target = expectedTarget(*attempt);
        if (!target || !(*target == attempt->target) || !effective.value("unsupported").toArray().isEmpty()) return false;
    }
    return true;
}
void MainWindow::clearCredentialDialog() { auto dialog = credentialDialog_; credentialDialog_.clear(); if (dialog) dialog->accept(); }
void MainWindow::cancelCredentials() {
    ++credentialToken_; auto dialog = credentialDialog_; credentialDialog_.clear(); credentialPage_.clear();
    if (credentialAttempt_) { credentialAttempt_->savePassword.reset(); credentialAttempt_->credentials.reset(); credentialAttempt_->sshAuthentication.reset(); credentialAttempt_->vncAuthentication.reset(); } credentialAttempt_.reset();
    if (dialog) dialog->reject();
    if (!closeApproved_) updateFileActions();
    if (folderConnect_ && !closeApproved_) QTimer::singleShot(0, this, [this] { continueFolderConnect(); });
    if (!reconnectQueue_.isEmpty()) QTimer::singleShot(0, this, [this] { continueReconnectAll(); });
}
QWidget* MainWindow::credentialHost() {
    if (auto* window = fullscreenWindowOf(credentialPage_)) return window;
    return this;
}
void MainWindow::promptCredentials(Attempt attempt) {
    if (!validAttempt(attempt)) return;
    if (attempt->target.protocol == "vnc") {
        // No saved password: connect and ask only if the server requires one
        // (SessionPane shows the Password prompt during the handshake).
        attempt->vncAuthentication = vncPromptAuthentication(); finishCredentials(attempt); return;
    }
    if (sshProtocol(attempt->target.protocol)) {
        const bool freshTemporary = attempt->profile.isEmpty() && !attempt->replacing;
        auto* dialog = new SshCredentialsDialog({attempt->target.endpoint() + (attempt->hopReady ? " (SSH tunnel)" : ""), attempt->target.username, attempt->target.sshAuth,
            attempt->target.sshKeyPath, !attempt->replacing || !attempt->profile.isEmpty(), freshTemporary, freshTemporary},
            [this, attempt](std::optional<TransientSshCredentials> credentials) {
                if (!validAttempt(attempt)) return; credentialDialog_.clear();
                if (!credentials) { cancelCredentials(); return; }
                auto target = attempt->target; target.username = credentials->username;
                target.sshAuth = credentials->auth; target.sshKeyPath = credentials->keyPath;
                attempt->save = credentials->save;
                if (attempt->save && target.sshAuth == "password" && credentials->authentication.size()) attempt->savePassword = credentials->authentication.clone();
                const auto normalized = normalizeSshTarget(target);
                if (!normalized || normalized->username.isEmpty()) { cancelCredentials(); fail("Invalid SSH username or target."); return; }
                try {
                    attempt->sshAuthentication = target.sshAuth == "private_key" ?
                        sshPrivateKeyAuthentication(target.sshKeyPath, std::move(credentials->authentication)) :
                        sshPasswordAuthentication(std::move(credentials->authentication));
                } catch (const rust::Error&) { cancelCredentials(); fail("SSH authentication exceeds supported limits."); return; }
                attempt->authenticatedTarget = *normalized; finishCredentials(attempt);
            }, credentialHost());
        credentialDialog_ = dialog; dialog->open(); return;
    }
    PromptCredentialProvider provider;
    const bool freshTemporary = attempt->profile.isEmpty() && !attempt->replacing;
    credentialDialog_ = provider.request(credentialHost(), {attempt->target.endpoint(), attempt->target.username, !attempt->replacing || !attempt->profile.isEmpty(), attempt->target.domain, attempt->target.protocol == "rdp", freshTemporary, attempt->target.protocol},
        [this, attempt](std::optional<TransientCredentials> credentials) {
            if (!validAttempt(attempt)) return; credentialDialog_.clear();
            if (!credentials) { cancelCredentials(); return; }
            auto target = attempt->target; target.username = credentials->username; target.domain = credentials->domain;
            if (!normalizeSessionTarget(target)) { cancelCredentials(); fail("Invalid " + protocolLabel(target.protocol) + " username or target."); return; }
            attempt->save = credentials->save;
            if (attempt->save && !credentials->password.isEmpty()) attempt->savePassword = Secret(credentials->password);
            attempt->credentials = std::move(credentials); finishCredentials(attempt);
        });
}
QString MainWindow::tunnelProfile(const DocumentContext& doc, const QString& profile) {
    const auto name = doc.profiles().value(profile).value("effective").toObject().value("ssh_tunnel").toString().trimmed();
    // As in mRemoteNG, the first one in the tree counts.
    if (!name.isEmpty()) for (const auto& id : doc.order()) {
        const auto candidate = doc.profiles().value(id);
        if (candidate.value("kind") == "connection" && candidate.value("name").toString().trimmed() == name && candidate.value("effective").toObject().value("protocol") == "ssh") return id;
    }
    return {};
}
std::optional<QStringList> MainWindow::tunnelPath(const DocumentContext& doc, const QString& profile) {
    QStringList path; auto current = profile;
    while (true) {
        const auto name = doc.profiles().value(current).value("effective").toObject().value("ssh_tunnel").toString().trimmed();
        const auto found = tunnelProfile(doc, current); if (name.isEmpty() || found == current) return path;
        const auto problem = found.isEmpty() ? QString("this file has no SSH connection with that name.") :
            path.contains(found) || found == profile ? QString("the connections lead back to each other.") : path.size() == 8 ? QString("more than 8 connections follow each other.") :
            !doc.profiles().value(found).value("effective").toObject().value("unsupported").toArray().isEmpty() ? QString("that connection has unsupported settings; edit them first.") : QString();
        if (!problem.isEmpty()) { fail("Cannot use the SSH tunnel \"" + name + "\": " + problem); return std::nullopt; }
        current = found; path.prepend(current);
    }
}
void MainWindow::signInTunnel(DocumentId document, const QString& profile, Panel owner, SessionPane* replacement, std::function<void(TunnelHops)> complete) {
    const auto doc = context(document); if (!doc || profile.isEmpty()) { complete({}); return; }
    if (doc->profiles().value(profile).value("effective").toObject().value("protocol") == "serial") { complete({}); return; } // a port of this computer
    auto path = tunnelPath(*doc, profile); if (!path) return;
    if (path->isEmpty()) complete({}); else signInHop(document, std::move(*path), std::make_shared<std::vector<TunnelHop>>(), owner, replacement, std::move(complete));
}
void MainWindow::signInHop(DocumentId document, QStringList path, TunnelHops hops, Panel owner, QPointer<SessionPane> replacement, std::function<void(TunnelHops)> complete) {
    if (path.isEmpty()) { complete(std::move(hops)); return; }
    const auto doc = context(document); if (!doc) return;
    const auto id = path.takeFirst(); const auto name = doc->profiles().value(id).value("name").toString(); const auto target = attemptTarget(*doc, id, {});
    if (!target) { fail("The SSH tunnel \"" + name + "\" has no valid host name and port."); return; }
    beginFileCredentials(document, id, *target, owner, replacement, false, {}, {}, [=](SessionTarget signedIn, rust::Box<rm::ssh::Authentication> authentication) {
        hops->push_back({name, std::move(signedIn), std::move(authentication)}); signInHop(document, path, hops, owner, replacement, complete);
    });
}
void MainWindow::saveAttempt(const Attempt& attempt, const SessionTarget& target) {
    if (!attempt->save || closeApproved_) return;
    attempt->save = false;
    std::shared_ptr<Secret> password;
    if (attempt->savePassword) password = std::make_shared<Secret>(std::move(*attempt->savePassword));
    attempt->savePassword.reset();
    guard([this, target, password] { saveTargetToFile(target, password); });
}
void MainWindow::finishCredentials(Attempt attempt) {
    if (!validAttempt(attempt)) return;
    if (attempt->target.protocol == "vnc") {
        if (!attempt->vncAuthentication) return;
        clearCredentialDialog(); credentialAttempt_.reset(); credentialPage_.clear();
        auto authentication = std::move(attempt->vncAuthentication); attempt->vncAuthentication.reset();
        attachSession(attempt->profile, attempt->target, false, attempt->owner, attempt->page, {}, attempt->document, {}, std::move(authentication), attempt->hops);
        updateFileActions(); return;
    }
    if (sshProtocol(attempt->target.protocol)) {
        if (!attempt->sshAuthentication) {
            if (!attempt->credentials || attempt->target.sshAuth != "password") return;
            try { attempt->sshAuthentication = sshPasswordAuthentication(Secret(std::move(attempt->credentials->password))); }
            catch (const rust::Error&) { cancelCredentials(); fail("SSH authentication exceeds supported limits."); return; }
            attempt->credentials.reset();
        }
        const auto target = attempt->authenticatedTarget.value_or(attempt->target);
        if (target.username.isEmpty()) { cancelCredentials(); fail("SSH requires a username."); return; }
        clearCredentialDialog(); credentialAttempt_.reset(); credentialPage_.clear();
        auto authentication = std::move(attempt->sshAuthentication); attempt->sshAuthentication.reset();
        if (attempt->hopReady) attempt->hopReady(target, std::move(*authentication));
        else attachSession(attempt->profile, target, false, attempt->owner, attempt->page, {}, attempt->document, std::move(authentication), {}, attempt->hops);
        saveAttempt(attempt, target);
        updateFileActions(); if (folderConnect_) QTimer::singleShot(0, this, [this] { continueFolderConnect(); });
        if (!reconnectQueue_.isEmpty()) QTimer::singleShot(0, this, [this] { continueReconnectAll(); }); return;
    }
    if (!attempt->credentials) return;
    auto target = attempt->target;
    if (!attempt->replacing || !attempt->profile.isEmpty()) { target.username = attempt->credentials->username; target.domain = attempt->credentials->domain; }
    const auto normalized = normalizeSessionTarget(target); if (!normalized) { cancelCredentials(); fail("Invalid " + protocolLabel(target.protocol) + " username or target."); return; }
    std::optional<rust::Box<rm::ssh::Authentication>> password;
    if (const auto label = protocolLabel(normalized->protocol); normalized->protocol == "winrm" || normalized->protocol == "ftp") {
        if (normalized->username.isEmpty()) { cancelCredentials(); fail(label + " requires a username."); return; }
        try { password = sshPasswordAuthentication(Secret(std::move(attempt->credentials->password))); }
        catch (const std::exception&) { cancelCredentials(); fail("The " + label + " password must be at most 4096 UTF-8 bytes."); return; }
    }
    clearCredentialDialog(); credentialAttempt_.reset(); credentialPage_.clear();
    auto credentials = std::move(attempt->credentials); attempt->credentials.reset();
    attachSession(attempt->profile, *normalized, false, attempt->owner, attempt->page, std::move(credentials), attempt->document, std::move(password), {}, attempt->hops);
    saveAttempt(attempt, *normalized); updateFileActions();
    if (folderConnect_) QTimer::singleShot(0, this, [this] { continueFolderConnect(); });
}
void MainWindow::connectDifferent() {
    const ProfileReference reference{selectedDocument(), selectedId()};
    guard([this, reference] {
        if (!selectConnectionProfile(reference)) return;
        const auto id = selectedId(); const auto target = committedTarget(id); if (!target) return;
        for (auto* pane : sessionPages()) if (pane->profile() == id && pane->document() == editorDocument_) { reconnectPane(pane, true); return; }
        requestSession(id, *target, false, currentPanel(), nullptr, true, editorDocument_);
    });
}
