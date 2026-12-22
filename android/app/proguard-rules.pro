# SatHunterSDR R8 rules.
#
# JNI: the Rust core exports Java_io_z2labs_sathunter_Native_<method>, so the class and its native
# methods must keep their names.
-keep class io.z2labs.sathunter.Native { *; }
-keepclasseswithmembernames,includedescriptorclasses class * { native <methods>; }

# Stack traces in the Play console: keep line numbers (the mapping file restores the names)
-keepattributes SourceFile,LineNumberTable
-renamesourcefileattribute SourceFile
