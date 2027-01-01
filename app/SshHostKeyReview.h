#pragma once
#include "SshHostKeyService.h"
#include <QDialog>
#include <QPointer>
#include <QWidget>

// Decides about the key of one SSH server: a key the user trusts already is accepted, and any
// other is shown in a dialog over the window. Sessions, jump hosts and Transfer File use it.
class SshHostKeyReview final : public QObject {
    Q_OBJECT
public:
    SshHostKeyReview(SshHostKeyService* trust, SshHostKey key, quint64 generation, QWidget* window);
    // Without an answer, this closes the dialog and saves nothing.
    ~SshHostKeyReview() override;
signals:
    // Sent once. The error says why the key could not be checked; it is empty when the user refused.
    void answered(bool allowed, QString error);
private:
    void check();
    void reply(const SshHostKeyReply& reply);
    void answer(bool allowed, const QString& error = {});
    const QPointer<SshHostKeyService> trust_;
    const SshHostKey key_;
    const quint64 generation_;
    QWidget* const window_;
    QPointer<QDialog> dialog_;
    QString request_;
    bool answered_ = false;
};
