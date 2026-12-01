cmake_minimum_required(VERSION 3.24)
project(PicaLensKWin VERSION 0.3.0 LANGUAGES CXX)

find_package(ECM 6.13 REQUIRED NO_MODULE)
list(APPEND CMAKE_MODULE_PATH ${ECM_MODULE_PATH})
include(KDEInstallDirs)

find_package(Qt6 6.8 REQUIRED COMPONENTS DBus Widgets)
find_package(KWin REQUIRED CONFIG)
if(NOT KWin_VERSION VERSION_EQUAL "6.3.6" AND NOT KWin_VERSION VERSION_EQUAL "6.7.5")
    message(FATAL_ERROR "PicaLens supports the KWin 6.3.6 and 6.7.5 development APIs, found ${KWin_VERSION}")
endif()

set(CMAKE_CXX_STANDARD 23)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_AUTOMOC ON)
list(APPEND CMAKE_AUTOMOC_MACRO_NAMES KWIN_EFFECT_FACTORY_SUPPORTED_ENABLED)

add_library(picalens MODULE effect.cpp presentation.cpp gpu_presentation.cpp inputfilter.cpp)
qt_add_resources(picalens shaders
    PREFIX "/picalens/shaders"
    BASE "../src/shaders"
    FILES
        ../src/shaders/fsr1.glsl
        ../src/shaders/sgsr1.glsl
        ../src/shaders/easu-pass.glsl
        ../src/shaders/rcas-pass.glsl
        ../src/shaders/sgsr-pass.glsl
        ../src/shaders/cas.glsl
        ../src/shaders/sharp-bilinear.glsl
        ../src/shaders/crt.glsl
        ../src/shaders/deband.glsl)
set_target_properties(picalens PROPERTIES PREFIX "")
target_link_libraries(picalens PRIVATE KWin::kwin Qt6::DBus Qt6::Widgets)
if(KWin_VERSION VERSION_EQUAL "6.7.5")
    target_compile_definitions(picalens PRIVATE PICALENS_KWIN_67)
endif()
install(TARGETS picalens LIBRARY DESTINATION "${KDE_INSTALL_PLUGINDIR}/kwin/effects/plugins")
