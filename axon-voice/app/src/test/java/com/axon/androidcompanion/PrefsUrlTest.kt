package com.axon.androidcompanion

import org.junit.Assert.assertEquals
import org.junit.Test

class PrefsUrlTest {

    @Test
    fun bareIpWithPortGetsHttp() {
        assertEquals("http://192.168.1.10:3000", normalizeBaseUrl("192.168.1.10:3000/"))
    }

    @Test
    fun bareDomainGetsHttps() {
        assertEquals("https://axon.example.com", normalizeBaseUrl(" axon.example.com/ "))
    }

    @Test
    fun explicitSchemeIsKept() {
        assertEquals("http://35.207.39.147:3000", normalizeBaseUrl("HTTP://35.207.39.147:3000/"))
        assertEquals("https://axon.example.com", normalizeBaseUrl("https://axon.example.com"))
    }

    @Test
    fun emptyStaysEmpty() {
        assertEquals("", normalizeBaseUrl("   "))
    }
}
