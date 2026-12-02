package io.github.spillebulle.umber;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import java.io.File;
import java.io.FileNotFoundException;

/**
 * Lets Android's installer read the one package Umber has downloaded.
 *
 * AndroidX has a general one of these. This serves a single name out of a
 * single directory, which is the whole of what is wanted and cannot be asked
 * for anything else.
 */
public final class UpdateProvider extends ContentProvider {
    static final String TYPE = "application/vnd.android.package-archive";
    private static final String AUTHORITY = "io.github.spillebulle.umber.updates";

    /** The name update/apply.rs writes. */
    private static final String NAME = "umber-update.apk";

    static File file(Context context) {
        return new File(context.getFilesDir(), "cache/updates/" + NAME);
    }

    static Uri uri() {
        return Uri.parse("content://" + AUTHORITY + "/" + NAME);
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public String getType(Uri uri) {
        return TYPE;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (!uri().equals(uri) || !"r".equals(mode)) {
            throw new FileNotFoundException(uri.toString());
        }
        return ParcelFileDescriptor.open(file(getContext()), ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override
    public Cursor query(Uri uri, String[] columns, String where, String[] args, String order) {
        String[] wanted =
                columns != null
                        ? columns
                        : new String[] {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
        MatrixCursor cursor = new MatrixCursor(wanted, 1);
        if (uri().equals(uri)) {
            MatrixCursor.RowBuilder row = cursor.newRow();
            for (String column : wanted) {
                if (OpenableColumns.DISPLAY_NAME.equals(column)) {
                    row.add(NAME);
                } else if (OpenableColumns.SIZE.equals(column)) {
                    row.add(file(getContext()).length());
                } else {
                    row.add(null);
                }
            }
        }
        return cursor;
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        return null;
    }

    @Override
    public int delete(Uri uri, String where, String[] args) {
        return 0;
    }

    @Override
    public int update(Uri uri, ContentValues values, String where, String[] args) {
        return 0;
    }
}
