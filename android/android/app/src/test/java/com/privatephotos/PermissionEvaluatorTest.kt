package com.privatephotos

import android.Manifest
import android.app.Application
import android.content.pm.PackageManager
import androidx.test.core.app.ApplicationProvider
import com.privatephotos.model.PermissionScope
import com.privatephotos.permissions.PermissionEvaluator
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class PermissionEvaluatorTest {

    private fun grantPermissions(vararg perms: String) {
        val app = ApplicationProvider.getApplicationContext<Application>()
        shadowOf(app).grantPermissions(*perms)
    }

    private fun denyPermissions(vararg perms: String) {
        val app = ApplicationProvider.getApplicationContext<Application>()
        shadowOf(app).denyPermissions(*perms)
    }

    @Test
    fun permissionsToRequestMatchesApiLevelMatrix() {
        assertArrayEquals(
            arrayOf(
                Manifest.permission.READ_EXTERNAL_STORAGE,
                Manifest.permission.READ_CONTACTS,
                Manifest.permission.READ_CALL_LOG,
            ),
            PermissionEvaluator.permissionsToRequest(28),
        )
        assertArrayEquals(
            arrayOf(
                Manifest.permission.READ_EXTERNAL_STORAGE,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
                Manifest.permission.READ_CONTACTS,
                Manifest.permission.READ_CALL_LOG,
            ),
            PermissionEvaluator.permissionsToRequest(29),
        )
        assertArrayEquals(
            arrayOf(
                Manifest.permission.READ_MEDIA_IMAGES,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
                Manifest.permission.READ_CONTACTS,
                Manifest.permission.READ_CALL_LOG,
            ),
            PermissionEvaluator.permissionsToRequest(33),
        )
        assertArrayEquals(
            arrayOf(
                Manifest.permission.READ_MEDIA_IMAGES,
                Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
                Manifest.permission.READ_CONTACTS,
                Manifest.permission.READ_CALL_LOG,
            ),
            PermissionEvaluator.permissionsToRequest(34),
        )

        assertFalse(PermissionEvaluator.canReselectPartial(33))
        assertTrue(PermissionEvaluator.canReselectPartial(34))
    }

    @Test
    fun evaluatesApi28ThroughApi35FullPartialAndDeniedStates() {
        val context = ApplicationProvider.getApplicationContext<Application>()

        // API 28: READ_EXTERNAL_STORAGE only
        denyPermissions(
            Manifest.permission.READ_EXTERNAL_STORAGE,
            Manifest.permission.READ_MEDIA_IMAGES,
            Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED,
            Manifest.permission.ACCESS_MEDIA_LOCATION,
        )
        assertEquals(PermissionScope.DENIED, PermissionEvaluator.evaluate(context, 28).scope)

        grantPermissions(Manifest.permission.READ_EXTERNAL_STORAGE)
        val api28Full = PermissionEvaluator.evaluate(context, 28)
        assertEquals(PermissionScope.FULL, api28Full.scope)
        assertTrue(api28Full.hasMediaLocation)

        // API 29..32: tracks ACCESS_MEDIA_LOCATION separately
        val api29NoLoc = PermissionEvaluator.evaluate(context, 29)
        assertEquals(PermissionScope.FULL, api29NoLoc.scope)
        assertFalse(api29NoLoc.hasMediaLocation)

        grantPermissions(Manifest.permission.ACCESS_MEDIA_LOCATION)
        assertTrue(PermissionEvaluator.evaluate(context, 31).hasMediaLocation)

        // API 33: requires READ_MEDIA_IMAGES
        assertEquals(PermissionScope.DENIED, PermissionEvaluator.evaluate(context, 33).scope)
        grantPermissions(Manifest.permission.READ_MEDIA_IMAGES)
        assertEquals(PermissionScope.FULL, PermissionEvaluator.evaluate(context, 33).scope)

        // API 34+: distinguishes SELECTED vs FULL vs DENIED
        denyPermissions(Manifest.permission.READ_MEDIA_IMAGES)
        assertEquals(PermissionScope.DENIED, PermissionEvaluator.evaluate(context, 34).scope)

        grantPermissions(Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED)
        val partial = PermissionEvaluator.evaluate(context, 34)
        assertEquals(PermissionScope.SELECTED, partial.scope)
        assertTrue(partial.hasMediaLocation)

        grantPermissions(Manifest.permission.READ_MEDIA_IMAGES)
        assertEquals(PermissionScope.FULL, PermissionEvaluator.evaluate(context, 35).scope)
    }
}
