#pragma once
#include <QObject>
#include <QStringList>
#include <functional>
class QThread;

// Connection files the user opened beyond the default one. They reopen at
// startup until the user closes them. File work stays off the GUI thread.
class OpenFileList final : public QObject {
    Q_OBJECT
public:
    explicit OpenFileList(QString path, QObject* parent = nullptr);
    ~OpenFileList() override;
    // Reports the files to reopen and those deleted since, which are forgotten.
    void load(std::function<void(QStringList paths, QStringList deleted)> complete);
    // Writes are serialized; an unchanged list is not rewritten.
    void save(QStringList paths);
private:
    QString path_;
    QThread* thread_ = nullptr;
    QObject* worker_ = nullptr;
    QStringList saved_;
    // Files whose folder is missing too, e.g. on an unplugged disk: skipped but still remembered.
    QStringList unreachable_;
    bool loaded_ = false;
};
