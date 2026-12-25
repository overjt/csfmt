using System;

class AAttribute : Attribute {}

class C
{
    int Bar() { return 0; }

    int Goo
    {
        [A]
        get
        {
            return Bar();
        }
    }
}