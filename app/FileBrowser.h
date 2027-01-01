#pragma once
#include "RemoteFiles.h"
#include <QHash>
#include <QPointer>
#include <QStringList>
#include <QWidget>
#include <functional>
class QAction;
class QDialog;
class QLabel;
class QLineEdit;
class QTimer;
class QTreeView;
class QTreeWidget;
class QTreeWidgetItem;
class RemoteFileModel;

// The files on an SFTP or FTP server. It knows neither: requests go out through the backend and
// their events come back through fileEvent().
class FileBrowser final : public QWidget {
    Q_OBJECT
public:
    struct Backend {
        std::function<quint64(const RemoteFileRequest&)> request; // returns an ID, or 0 when it cannot be sent
        std::function<void(quint64)> cancel;
        // The name for a file on this computer; empty when it cannot have one.
        std::function<QString(const QString&)> localName;
    };
    explicit FileBrowser(QWidget* parent = nullptr);
    // Shows the folder that the server starts in. An empty backend ends every running transfer.
    void setBackend(Backend backend);
    void fileEvent(const RemoteFileEvent& event);
    QString path() const { return path_; }
    void open(const QString& path);
    void refresh();
    // Asks before anything is replaced. An empty folder is the one that is shown.
    void upload(const QStringList& localPaths, const QString& folder = {});
    void download(const QList<RemoteFile>& files, const QString& localFolder);
    void setNativeDialogs(bool native) { nativeDialogs_ = native; }
signals:
    // Something the user should hear about when looking at another tab.
    void failed(QString text);
private:
    struct Transfer { QTreeWidgetItem* item; bool upload; QString folder, name; qint64 started = 0; };
    struct Operation { QString select; bool deletes = false; };
    QList<RemoteFile> selected() const;
    void activate(const QModelIndex& index);
    void goUp();
    void say(const QString& text, bool error = false);
    void updateActions();
    void updateSummary();
    void showContextMenu(const QPoint& position);
    bool validName(const QString& name);
    void makeFolder();
    void rename(const RemoteFile& file, const QString& name);
    void remove();
    void changeMode();
    void chooseUpload(bool folder);
    void chooseDownload();
    void startUploads(const QList<QPair<QString, QString>>& files, const QString& folder);
    void startDownload(const RemoteFile& file, const QString& folder, const QString& target, bool replace);
    void operate(const RemoteFileRequest& request, Operation operation);
    void addTransfer(quint64 id, bool upload, const QString& name, const QString& folder);
    void endTransfer(quint64 id, const QString& status, bool problem);
    void cancelTransfers(bool all);
    void changed(const QString& folder);
    void present(QDialog* dialog, const QString& name);
    Backend backend_;
    bool nativeDialogs_ = true;
    QString path_, home_, wanted_, select_;
    quint64 listing_ = 0;
    QHash<quint64, Transfer> transfers_;
    QHash<quint64, Operation> operations_;
    QPointer<QDialog> dialog_;
    RemoteFileModel* model_;
    QTreeView* view_;
    QTreeWidget* list_;
    QWidget* transferPanel_;
    QLineEdit* address_;
    QLabel *message_, *summary_;
    QTimer* reload_;
    QAction *up_, *homeAction_, *refresh_, *newFolder_, *upload_, *uploadFolder_, *download_, *delete_, *rename_, *mode_, *copyPath_, *open_, *cancel_, *clear_;
};
