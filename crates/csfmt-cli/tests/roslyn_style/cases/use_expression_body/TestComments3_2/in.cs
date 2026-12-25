using System;

class C
{
    Exception Bar() => new Exception();

    void Goo()
    {
        // Comment
        throw Bar();
    }
}