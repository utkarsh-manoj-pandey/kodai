from setuptools import setup, find_packages

setup(
    name="kodai",
    version="0.1.0",
    description="Low-RAM Native Rust + Python Local AI Coding Agent",
    author="Utkarsh",
    packages=find_packages(),
    include_package_data=True,
    package_data={
        "kodai.gui": ["static/*"],
    },
    entry_points={
        "console_scripts": [
            "kodai=kodai.main:main",
        ],
    },
    python_requires=">=3.10",
)
