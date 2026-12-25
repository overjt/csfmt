using System;

class C
{
    Exception Bar() => new Exception();

    void Goo()
    {
        throw Bar(); // Comment
    }
}